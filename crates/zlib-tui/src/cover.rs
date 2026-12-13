//! 封面：终端图形能力探测、每个书单页的封面状态机、封面槽位的几何、占位绘制。
//!
//! 对应 Go 版本 `book_cover.go` 的界面部分。网络和解码在 `zlib-eapi` / `zlib-app`
//! （见 `CoverService`），这里只管"什么时候取、取了放哪、怎么画"。
//!
//! # 和渲染约定的关系
//!
//! 这个项目的渲染是纯函数 `App::render(&self, frame)`，而 `ratatui-image` 的有状态组件
//! 需要 `&mut`。所以这里用它**无状态**的 `Image` 组件：封面在后台任务里一次性生成好
//! `Protocol`（解码、缩放、Sixel/Kitty 编码都是重活，不能放在渲染里），渲染时只是只读地
//! 把它画出来。封面槽位大小固定（18×9 个字符格），不会因为窗口缩放而需要重新编码。
//!
//! # 封面画在哪
//!
//! 只画在"选中书籍卡片"的左侧，和 Go 版一致：卡片内容区正好 9 行。窗口不够大
//! （宽 < 100 或高 < 20）时整块不出现，卡片文字照常占满。

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use image::DynamicImage;
use image::imageops::FilterType;
use ratatui::Frame;
use ratatui::layout::{Rect, Size};
use ratatui::text::Line;
use ratatui_image::picker::Picker;
use ratatui_image::picker::cap_parser::QueryStdioOptions;
use ratatui_image::protocol::Protocol;
use ratatui_image::{Image, Resize};
use tokio::task::AbortHandle;
use zlib_app::{CoverCache, CoverService};
use zlib_eapi::{Client, CoverError};

use crate::page::{Cx, ScreenId, TaskMsg};
use crate::text;
use crate::theme::Theme;
use crate::widgets::{self, fg};

/// 封面槽位尺寸（字符格）。9 行 = 11 行卡片去掉上下边框，与 Go 版一致。
pub const COVER_COLS: u16 = 18;
pub const COVER_ROWS: u16 = 9;
/// 槽位左上角在页面里的位置：标题行、状态行之后是卡片上边框（第 2 行），内容从第 3 行开始；
/// 左边留出边框和一个空格。
const SLOT_X: u16 = 2;
const SLOT_Y: u16 = 3;
/// 卡片文字要让出的列数：封面宽度再加一列间隔。
pub const CARD_INDENT: usize = COVER_COLS as usize + 1;
/// 窗口至少这么大才显示封面（与 Go 版一致）。
const MIN_WIDTH: u16 = 100;
const MIN_HEIGHT: u16 = 20;

/// 最多保留多少张封面的编码结果。Sixel / Kitty 编码后每张可能有几百 KB，不能无限攒。
const MAX_RETAINED: usize = 12;
/// 预取光标前后各多少本。
pub const PREFETCH_RADIUS: usize = 4;
/// 同时进行的封面请求上限，给第三方 CDN 留点面子。
const MAX_CONCURRENT: usize = 8;

// ---------------------------------------------------------------------------
// 终端图形能力
// ---------------------------------------------------------------------------

/// 终端能力是整个进程共享的事实，探测一次，之后到处只读。放进 `Cx` 的话每个构造 `Cx`
/// 的地方（包括测试）都得改；测试里不设置它，封面功能就自动关闭，现有测试不受影响。
static PICKER: OnceLock<Picker> = OnceLock::new();

/// 探测终端支持的图片协议和字体像素尺寸。**必须在开始读 stdin 之前调用**：探测靠向终端发
/// 查询序列再读回应，和输入线程抢 stdin 的话两边都会读到乱码。
///
/// 等终端回应探测查询的最长时间（毫秒）。库默认是 2000。
///
/// 能回应的终端（本地几毫秒，SSH 也远小于 1 秒）不受影响；完全不回应的终端——例如 Windows
/// ConPTY 并不总能把应答送到子进程——每次启动都要白等满这个时间，所以取一个更短的值。
/// 超时之后只是退化成半块字符，封面仍然能显示。
const PROBE_TIMEOUT_MS: i32 = 1000;

/// 终端不支持任何图片协议时退化成"半块字符"（`▀` 加前景/背景色），仍然能看出封面的大概样子；
/// 不想要封面（或不想向 CDN 发请求）的用户用 `ZLIB_COVERS=off` 关掉。
///
/// `covers_enabled` 由调用方从设置里取（`ctx.settings().covers_enabled()`），这里不再自己去读。
pub fn init(covers_enabled: bool) {
    if !covers_enabled {
        return;
    }
    let options = QueryStdioOptions {
        timeout_ms: PROBE_TIMEOUT_MS,
        ..QueryStdioOptions::default()
    };
    let picker =
        Picker::from_query_stdio_with_options(options).unwrap_or_else(|_| Picker::halfblocks());
    let _ = PICKER.set(picker);
}

fn global_picker() -> Option<Picker> {
    PICKER.get().cloned()
}

/// 窗口是否大到放得下封面槽位。
pub fn slot_fits(width: u16, height: u16) -> bool {
    width >= MIN_WIDTH && height >= MIN_HEIGHT
}

/// 槽位在页面区域里的位置。
pub fn slot_rect(area: Rect) -> Rect {
    Rect::new(area.x + SLOT_X, area.y + SLOT_Y, COVER_COLS, COVER_ROWS)
}

/// 把编码好的图片在槽位里居中（图片按比例缩放，通常不会正好填满 18×9）。
pub fn centered(slot: Rect, size: Size) -> Rect {
    let width = size.width.min(slot.width);
    let height = size.height.min(slot.height);
    Rect::new(
        slot.x + (slot.width - width) / 2,
        slot.y + (slot.height - height) / 2,
        width,
        height,
    )
}

/// 把解码后的图片编码成适合当前终端的 `Protocol`（缩放到槽位大小）。CPU 密集，只能在
/// 阻塞线程里调用。
pub fn build_protocol(picker: &Picker, image: DynamicImage) -> Result<Protocol, CoverError> {
    picker
        // `Scale`：小图也放大到填满槽位；`Triangle`（双线性）比最近邻好看，开销也不大。
        .new_protocol(
            image,
            Size::new(COVER_COLS, COVER_ROWS),
            Resize::Scale(Some(FilterType::Triangle)),
        )
        .map_err(|_| CoverError::BadImage)
}

// ---------------------------------------------------------------------------
// 状态机
// ---------------------------------------------------------------------------

pub enum Slot {
    /// 请求已发出，等结果。
    Loading,
    /// 已经编码好，随时可以画。装箱因为 `Protocol` 很大，而大多数槽位是 `Loading` / `Failed`。
    Ready(Box<Protocol>),
    /// 取不到或解不了。本页内不重试（和 Go 版一致）：失败往往是这本书确实没封面。
    Failed,
}

/// 一个书单页的封面状态：已有的封面、正在进行的请求、淘汰顺序。
///
/// 没有 `Picker` 时是"禁用"状态：不规划任何请求，界面完全不出现封面。
#[derive(Default)]
pub struct CoverStore {
    picker: Option<Picker>,
    cache: Option<CoverCache>,
    slots: HashMap<String, Slot>,
    /// 最久没用过的在前。只记录已经有结果的槽位（`Ready` / `Failed`）。
    recency: Vec<String>,
    handles: HashMap<String, AbortHandle>,
}

impl CoverStore {
    /// 生产用：取全局探测结果和默认缓存目录。
    pub fn new() -> Self {
        Self {
            picker: global_picker(),
            cache: CoverCache::default_location(),
            ..Self::default()
        }
    }

    /// 测试用：指定终端能力，不碰磁盘缓存。
    #[cfg(test)]
    pub fn with_picker(picker: Option<Picker>) -> Self {
        Self {
            picker,
            ..Self::default()
        }
    }

    /// 当前窗口大小下是否显示封面。
    pub fn active(&self, width: u16, height: u16) -> bool {
        self.picker.is_some() && slot_fits(width, height)
    }

    pub fn slot(&self, url: &str) -> Option<&Slot> {
        self.slots.get(url)
    }

    /// 后台任务需要的东西：终端能力和缓存。禁用时没有。
    pub fn loader(&self) -> Option<(Picker, Option<CoverCache>)> {
        self.picker.clone().map(|p| (p, self.cache.clone()))
    }

    /// 规划这一轮要发起哪些请求，返回要下载的 URL，并把它们标记为 `Loading`。
    ///
    /// `candidates` 按优先级排好，**第一个是当前选中的书**：它不受并发上限限制
    /// （用户正盯着它看），其余的按顺序补满并发额度。已经有结果或正在加载的、没有封面
    /// 地址的都跳过。
    pub fn plan(&mut self, candidates: &[Option<String>]) -> Vec<String> {
        let mut started = Vec::new();
        for (rank, candidate) in candidates.iter().enumerate() {
            let Some(url) = candidate.as_deref().filter(|u| !u.is_empty()) else {
                continue;
            };
            if self.slots.contains_key(url) {
                // 窗口里仍然需要它：标记为最近用过，别被淘汰。
                self.touch(url);
                continue;
            }
            // 并发数 = 正在加载的槽位数（本轮刚标记的也算）。不依赖调用方有没有及时 `track`。
            let urgent = rank == 0;
            if !urgent && self.loading() >= MAX_CONCURRENT {
                continue;
            }
            self.slots.insert(url.to_string(), Slot::Loading);
            started.push(url.to_string());
        }
        started
    }

    /// 登记后台任务的句柄，页面关闭时据此中止。
    pub fn track(&mut self, url: &str, handle: AbortHandle) {
        self.handles.insert(url.to_string(), handle);
    }

    /// 收到一个封面的结果。`keep` 是当前选中书的封面地址，淘汰时绝不动它。
    pub fn finish(
        &mut self,
        url: &str,
        result: Result<Box<Protocol>, CoverError>,
        keep: Option<&str>,
    ) {
        self.handles.remove(url);
        let slot = match result {
            Ok(protocol) => Slot::Ready(protocol),
            Err(_) => Slot::Failed,
        };
        self.slots.insert(url.to_string(), slot);
        self.touch(url);
        self.evict(keep);
    }

    fn touch(&mut self, url: &str) {
        if matches!(self.slots.get(url), Some(Slot::Loading) | None) {
            return;
        }
        self.recency.retain(|u| u != url);
        self.recency.push(url.to_string());
    }

    /// 超出保留上限时淘汰最久没用的。`Loading` 的不在 `recency` 里，所以不会被淘汰。
    fn evict(&mut self, keep: Option<&str>) {
        while self.recency.len() > MAX_RETAINED {
            let Some(pos) = self.recency.iter().position(|u| Some(u.as_str()) != keep) else {
                break;
            };
            let url = self.recency.remove(pos);
            self.slots.remove(&url);
        }
    }

    /// 中止所有进行中的请求（页面关闭时）。
    pub fn abort_all(&mut self) {
        for (url, handle) in self.handles.drain() {
            handle.abort();
            // 被中止的请求不会再回结果：把 `Loading` 清掉，免得它永远显示转圈。
            if matches!(self.slots.get(&url), Some(Slot::Loading)) {
                self.slots.remove(&url);
            }
        }
    }

    fn loading(&self) -> usize {
        self.slots
            .values()
            .filter(|s| matches!(s, Slot::Loading))
            .count()
    }

    #[cfg(test)]
    pub fn in_flight(&self) -> usize {
        self.loading()
    }

    #[cfg(test)]
    pub fn retained(&self) -> usize {
        self.recency.len()
    }
}

/// 在后台加载一张封面并编码成 `Protocol`。完成后以 `TaskMsg::Cover` 发回页面。
pub fn spawn_load(
    cx: &Cx,
    id: ScreenId,
    client: Arc<Client>,
    picker: Picker,
    cache: Option<CoverCache>,
    url: String,
) -> AbortHandle {
    cx.spawn(id, async move {
        let result = async {
            let image = CoverService::load(&client, cache.as_ref(), &url).await?;
            // 缩放和 Sixel / Kitty 编码是 CPU 密集的，放到阻塞线程池，别占着异步工作线程。
            tokio::task::spawn_blocking(move || build_protocol(&picker, image))
                .await
                .map_err(|_| CoverError::BadImage)?
        }
        .await;
        TaskMsg::Cover {
            url,
            result: result.map(Box::new),
        }
    })
}

// ---------------------------------------------------------------------------
// 绘制
// ---------------------------------------------------------------------------

/// 槽位里除"图片本身"以外的内容。图片由 [`render_image`] 在所有叠层页面之后单独画。
pub enum Placeholder {
    /// 正在加载。
    Loading { tick: usize },
    /// 这本书没有封面地址。
    Missing,
    /// 有地址但取不到 / 解不了。
    Unavailable,
    /// 图片已经就绪：这里只留一块空白，图片稍后画在上面。叠层页面（对话框、命令面板）
    /// 出现时图片不画，这块空白就是它的样子。
    Blank,
}

/// 把标签在 `width` 列里居中；标签比盒子宽时先截断，保证结果恰好 `width` 列、不会顶出边框。
fn centered_label(label: &str, width: usize) -> String {
    let label = text::truncate(label, width);
    let left = width.saturating_sub(text::width(&label)) / 2;
    text::fit(&format!("{}{label}", " ".repeat(left)), width)
}

/// 画槽位里的占位内容。
pub fn render_placeholder(f: &mut Frame, slot: Rect, kind: &Placeholder, th: &Theme) {
    let inner = (slot.width as usize).saturating_sub(2);
    let muted = fg(th.muted);
    let label = match kind {
        Placeholder::Blank => {
            // 空白块：用空格盖住下面卡片的背景即可，不画边框。
            let blank = " ".repeat(slot.width as usize);
            let lines: Vec<Line<'static>> =
                (0..slot.height).map(|_| Line::raw(blank.clone())).collect();
            widgets::lines(f, slot, lines);
            return;
        }
        Placeholder::Loading { tick } => widgets::spinner(*tick).to_string(),
        Placeholder::Missing => "No cover".to_string(),
        // 内框只有 16 列，标签必须放得下，否则会被截成 "Cover unavailab…"。
        Placeholder::Unavailable => "Unavailable".to_string(),
    };

    let rows = slot.height as usize;
    let middle = rows / 2;
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(rows);
    for row in 0..rows {
        let line = if row == 0 {
            format!("╭{}╮", "─".repeat(inner))
        } else if row + 1 == rows {
            format!("╰{}╯", "─".repeat(inner))
        } else if row == middle {
            format!(
                "│{}│",
                centered_label(&text::truncate(&label, inner), inner)
            )
        } else {
            format!("│{}│", " ".repeat(inner))
        };
        lines.push(Line::from(ratatui::text::Span::styled(line, muted)));
    }
    widgets::lines(f, slot, lines);
}

/// 画编码好的图片，在槽位里居中。
pub fn render_image(f: &mut Frame, slot: Rect, protocol: &Protocol) {
    let target = centered(slot, protocol.size());
    f.render_widget(Image::new(protocol), target);
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;

    fn urls(list: &[&str]) -> Vec<Option<String>> {
        list.iter()
            .map(|u| {
                if u.is_empty() {
                    None
                } else {
                    Some((*u).to_string())
                }
            })
            .collect()
    }

    fn store() -> CoverStore {
        CoverStore::with_picker(Some(Picker::halfblocks()))
    }

    /// 一张有渐变的图。纯黑图在半块字符下可能只设背景色、符号仍是空格，测不出"画了东西"。
    fn gradient() -> DynamicImage {
        DynamicImage::ImageRgb8(image::RgbImage::from_fn(40, 60, |x, y| {
            image::Rgb([(x * 6) as u8, (y * 4) as u8, 200])
        }))
    }

    /// 一张真的能用的 Protocol（半块字符）。
    fn protocol() -> Box<Protocol> {
        Box::new(build_protocol(&Picker::halfblocks(), gradient()).unwrap())
    }

    // ---- 几何 ----

    #[test]
    fn covers_need_a_window_at_least_100_by_20() {
        assert!(slot_fits(100, 20));
        assert!(!slot_fits(99, 20));
        assert!(!slot_fits(100, 19));
        assert!(slot_fits(200, 50));
    }

    #[test]
    fn the_slot_sits_inside_the_card_content_area() {
        // 页面第 0 行标题、第 1 行状态、第 2 行卡片上边框 → 内容从第 3 行开始，
        // 左边是边框 + 一个空格 → 第 2 列。9 行内容 = 11 行卡片 - 上下边框。
        let slot = slot_rect(Rect::new(0, 0, 120, 30));
        assert_eq!((slot.x, slot.y, slot.width, slot.height), (2, 3, 18, 9));
        // 槽位底边正好是卡片最后一行内容（卡片占第 2..=12 行，下边框是第 12 行）。
        assert_eq!(slot.y + slot.height, 12);
        assert_eq!(crate::pages::list::card_rows(120, 30), 11);
    }

    #[test]
    fn card_text_leaves_room_for_the_cover_plus_one_column() {
        assert_eq!(CARD_INDENT, 19);
    }

    #[test]
    fn images_are_centered_in_the_slot_and_never_larger_than_it() {
        let slot = Rect::new(2, 3, 18, 9);
        assert_eq!(centered(slot, Size::new(18, 9)), slot);
        assert_eq!(centered(slot, Size::new(10, 9)), Rect::new(6, 3, 10, 9));
        assert_eq!(centered(slot, Size::new(18, 5)), Rect::new(2, 5, 18, 5));
        // 比槽位大的图片（不该发生）被夹到槽位里，不会画出界。
        assert_eq!(centered(slot, Size::new(40, 40)), slot);
    }

    #[test]
    fn a_built_protocol_fits_inside_the_slot() {
        let p = protocol();
        let size = p.size();
        assert!(
            size.width <= COVER_COLS && size.height <= COVER_ROWS,
            "{size:?}"
        );
        assert!(size.width > 0 && size.height > 0);
    }

    // ---- 规划 ----

    #[test]
    fn a_disabled_store_is_inactive_whatever_the_window_size() {
        let off = CoverStore::default();
        assert!(!off.active(200, 60));
        assert!(off.loader().is_none());
        // 开着但窗口太小：同样不显示。
        assert!(!store().active(80, 24));
        assert!(store().active(120, 30));
    }

    #[test]
    fn planning_starts_the_selected_cover_first_and_skips_books_without_one() {
        let mut s = store();
        let started = s.plan(&urls(&["sel", "", "n1", "n2"]));
        assert_eq!(started, ["sel", "n1", "n2"]);
        assert_eq!(s.in_flight(), 3);
    }

    #[test]
    fn already_known_covers_are_not_requested_twice() {
        let mut s = store();
        assert_eq!(s.plan(&urls(&["a", "b"])), ["a", "b"]);
        // 同一个窗口再规划一次（每个 tick 都会）：已经在加载的不能重复发起。
        assert!(s.plan(&urls(&["a", "b"])).is_empty());
        s.finish("a", Ok(protocol()), None);
        s.finish("b", Err(CoverError::Unavailable), None);
        // 成功的和失败的都不重试。
        assert!(s.plan(&urls(&["a", "b"])).is_empty());
    }

    #[test]
    fn neighbours_stop_at_the_concurrency_limit_but_the_selected_cover_never_waits() {
        let mut s = store();
        // 选中的 + 10 个邻居：并发上限 8，所以只发出前 8 个。
        let many: Vec<String> = (0..11).map(|i| format!("u{i}")).collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        assert_eq!(s.plan(&urls(&refs)).len(), MAX_CONCURRENT);

        // 用户翻到了一本新书：它排第一，必须立刻发起，不能排在已满的队列后面。
        let started = s.plan(&urls(&["brand-new", "u0"]));
        assert_eq!(started, ["brand-new"]);
    }

    // ---- 结果与淘汰 ----

    #[test]
    fn a_result_replaces_the_loading_marker() {
        let mut s = store();
        s.plan(&urls(&["a", "b"]));
        s.finish("a", Ok(protocol()), None);
        s.finish("b", Err(CoverError::Unavailable), None);
        assert!(matches!(s.slot("a"), Some(Slot::Ready(_))));
        assert!(matches!(s.slot("b"), Some(Slot::Failed)));
        assert_eq!(s.in_flight(), 0);
    }

    #[test]
    fn eviction_drops_the_least_recently_used_and_never_the_selected_cover() {
        let mut s = store();
        for i in 0..=MAX_RETAINED {
            s.finish(&format!("u{i}"), Ok(protocol()), Some("u0"));
        }
        // 超出一个：u0 是最久的，但它是当前选中的，所以淘汰的是次久的 u1。
        assert_eq!(s.retained(), MAX_RETAINED);
        assert!(
            s.slot("u0").is_some(),
            "the selected cover must survive eviction"
        );
        assert!(s.slot("u1").is_none(), "the next-oldest goes instead");
        assert!(s.slot(&format!("u{MAX_RETAINED}")).is_some());
    }

    #[test]
    fn covers_still_inside_the_prefetch_window_count_as_recently_used() {
        let mut s = store();
        for i in 0..MAX_RETAINED {
            s.finish(&format!("u{i}"), Ok(protocol()), None);
        }
        // 窗口里仍然包含 u0：规划时把它标成最近用过，之后淘汰轮不到它。
        s.plan(&urls(&["u0"]));
        s.finish("new", Ok(protocol()), None);
        assert!(s.slot("u0").is_some());
        assert!(s.slot("u1").is_none());
    }

    #[test]
    fn loading_slots_are_never_evicted_out_from_under_their_request() {
        let mut s = store();
        s.plan(&urls(&["pending"]));
        for i in 0..(MAX_RETAINED + 3) {
            s.finish(&format!("u{i}"), Ok(protocol()), None);
        }
        assert!(matches!(s.slot("pending"), Some(Slot::Loading)));
    }

    #[test]
    fn aborting_clears_loading_markers_so_nothing_spins_forever() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let handle =
            rt.block_on(async { tokio::spawn(std::future::pending::<()>()).abort_handle() });
        let mut s = store();
        s.plan(&urls(&["a", "b"]));
        s.finish("b", Ok(protocol()), None);
        s.track("a", handle);

        s.abort_all();
        // 被中止的请求不会再回结果，`Loading` 必须清掉；已经有结果的不受影响。
        assert!(s.slot("a").is_none());
        assert!(matches!(s.slot("b"), Some(Slot::Ready(_))));
    }

    // ---- 绘制 ----

    fn draw(w: u16, h: u16, f: impl FnOnce(&mut Frame)) -> ratatui::buffer::Buffer {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|frame| f(frame)).unwrap();
        terminal.backend().buffer().clone()
    }

    fn rows(buf: &ratatui::buffer::Buffer) -> Vec<String> {
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect()
            })
            .collect()
    }

    fn th() -> Theme {
        crate::theme::named_theme(crate::theme::DEFAULT_THEME).unwrap()
    }

    #[test]
    fn placeholders_show_their_label_inside_a_box_of_exactly_the_slot_size() {
        let slot = Rect::new(2, 1, COVER_COLS, COVER_ROWS);
        for (kind, label) in [
            (Placeholder::Missing, "No cover"),
            (Placeholder::Unavailable, "Unavailable"),
        ] {
            let buf = draw(30, 12, |f| render_placeholder(f, slot, &kind, &th()));
            let rows = rows(&buf);
            assert!(rows[1].contains('╭') && rows[9].contains('╰'), "{rows:?}");
            assert!(rows[5].contains(label), "{label}: {rows:?}");
            // 不画出槽位：左边两列和右边都是空的。
            assert!(
                rows.iter().all(|r| r.chars().take(2).all(|c| c == ' ')),
                "{rows:?}"
            );
            assert!(
                rows[1]
                    .chars()
                    .skip(2 + COVER_COLS as usize)
                    .all(|c| c == ' '),
                "{rows:?}"
            );
        }
    }

    #[test]
    fn the_loading_placeholder_animates_with_the_tick() {
        let slot = Rect::new(0, 0, COVER_COLS, COVER_ROWS);
        let frames: Vec<String> = (0..4)
            .map(|tick| {
                rows(&draw(20, 9, |f| {
                    render_placeholder(f, slot, &Placeholder::Loading { tick }, &th())
                }))[4]
                    .clone()
            })
            .collect();
        assert!(
            frames.windows(2).any(|w| w[0] != w[1]),
            "spinner never changes: {frames:?}"
        );
    }

    #[test]
    fn a_blank_placeholder_wipes_the_slot_without_drawing_a_box() {
        let slot = Rect::new(1, 1, COVER_COLS, COVER_ROWS);
        let buf = draw(22, 11, |f| {
            // 先在槽位上铺满字符，模拟卡片文字，再用空白盖掉。
            let junk: Vec<Line<'static>> = (0..11).map(|_| Line::raw("x".repeat(22))).collect();
            widgets::lines(f, Rect::new(0, 0, 22, 11), junk);
            render_placeholder(f, slot, &Placeholder::Blank, &th());
        });
        let rows = rows(&buf);
        assert!(
            rows[1]
                .chars()
                .skip(1)
                .take(COVER_COLS as usize)
                .all(|c| c == ' '),
            "{rows:?}"
        );
        assert!(
            !rows.iter().any(|r| r.contains('╭')),
            "no border for a blank slot"
        );
        // 槽位以外的内容不受影响。
        assert!(rows[0].chars().all(|c| c == 'x'));
    }

    #[test]
    fn a_ready_image_is_drawn_inside_the_slot_and_nowhere_else() {
        let slot = Rect::new(2, 1, COVER_COLS, COVER_ROWS);
        let p = protocol();
        let buf = draw(30, 12, |f| render_image(f, slot, &p));
        let inside =
            |x: u16, y: u16| x >= slot.x && x < slot.right() && y >= slot.y && y < slot.bottom();
        let mut painted = 0;
        for y in 0..12 {
            for x in 0..30 {
                let cell = &buf[(x, y)];
                // "画了东西" = 符号不是空格，或者设了前景 / 背景色。
                let touched = cell.symbol() != " "
                    || cell.bg != ratatui::style::Color::Reset
                    || cell.fg != ratatui::style::Color::Reset;
                if touched {
                    painted += 1;
                    assert!(
                        inside(x, y),
                        "cell ({x},{y}) {:?} is outside the slot",
                        cell.symbol()
                    );
                }
            }
        }
        assert!(painted > 0, "the image drew nothing");
    }

    #[test]
    fn centered_labels_fit_the_box_even_when_they_are_too_long() {
        assert_eq!(text::width(&centered_label("ab", 10)), 10);
        assert_eq!(centered_label("ab", 10), "    ab    ");
        // 标签比盒子宽时不能把右边框顶出去。
        assert_eq!(
            text::width(&centered_label("a very long label indeed", 6)),
            6
        );
    }
}
