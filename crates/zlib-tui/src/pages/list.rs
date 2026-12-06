//! 书单页：搜索结果、收藏、推荐、最受欢迎、下载历史共用同一套布局。对应 Go 的
//! `searchSelectModel` / `historySelectModel` 与 `book_feed_view.go`。
//!
//! 布局规则（与 Go 一致，改动时务必同步 `feed_rows()` 与 `render`，否则滚动、选中与绘制会各算各的）：
//! - 标题与状态行在选中书籍卡片之上；宽 ≥ 78 且页高 ≥ 20 时卡片 11 行；宽 30..77 且页高 ≥ 24 时 13 行；否则 8 行。
//! - 卡片与表头之间空一行；页高 ≥ 15 时列表区与底部提示之间再空一行；
//!   页高 14 时省掉这行以保住一本书的位置；低于 14 行或窄于 30 列显示“放大终端”。
//! - 选中书籍的详情（EAPI `fetch_book`）在选中稳定 140ms 后加载，按 `id:hash` 缓存；
//!   移动到别的书不会让旧响应覆盖新卡片；加载期间列表里的数据仍然可见。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::KeyEvent;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use tokio::task::AbortHandle;
use zlib_app::AppError;
use zlib_core::{Book, Client, DownloadHistoryItem, SearchOptions};

use crate::keys;
use crate::netfail;
use crate::page::{Action, BookPage, Cx, Entry, Err, Nav, Page, ScreenId, TaskMsg, new_id};
use crate::pages::confirm::ConfirmPage;
use crate::pages::dir_picker::DirPicker;
use crate::pages::search_form::{self, SearchFormPage};
use crate::text;
use crate::theme::Theme;
use crate::widgets::{self, bold, fg};

/// 与直接命令 `search` 一致：服务端每页最多 50 本。
pub const SEARCH_PAGE_SIZE: u32 = 50;
/// 选中稳定多久后才请求详情，避免按住方向键时对每一本都发请求。
const DETAIL_DEBOUNCE: Duration = Duration::from_millis(140);

#[derive(Clone, Debug)]
pub enum Source {
    Search { query: String, opts: SearchOptions },
    Favorites,
    Recommended,
    MostPopular,
    History,
}

impl Source {
    fn title(&self) -> String {
        match self {
            Source::Search { query, .. } => format!("Search: {}", text::clean(query)),
            Source::Favorites => "Favorites".into(),
            Source::Recommended => "Recommended".into(),
            Source::MostPopular => "Most popular".into(),
            Source::History => "History".into(),
        }
    }

    /// 服务端分页的列表可以用 ←/→ 翻页；推荐/热门是一次返回的 feed。
    fn paged(&self) -> bool {
        matches!(
            self,
            Source::Search { .. } | Source::Favorites | Source::History
        )
    }

    /// 连接错误时 `d` 换完域名后要重新执行的命令（搜索保留查询，不保留筛选）。
    fn resume_command(&self) -> String {
        match self {
            Source::Search { query, .. } => format!("/search {query}"),
            Source::Favorites => "/favorites".into(),
            Source::Recommended => "/recommended".into(),
            Source::MostPopular => "/most-popular".into(),
            Source::History => "/history".into(),
        }
    }
}

enum State {
    Loading,
    Ready,
    Failed(Err),
}

#[derive(Default)]
struct Details {
    cache: HashMap<String, Book>,
    pending: HashSet<String>,
    failed: HashSet<String>,
    /// (书的引用, 到期时间)：到期后才发请求。
    due: Option<(String, Instant)>,
}

pub struct ListPage {
    id: ScreenId,
    client: Arc<Client>,
    source: Source,
    state: State,
    entries: Vec<Entry>,
    page: u32,
    total_pages: u32,
    cursor: usize,
    offset: usize,
    details: Details,
    detail_open: bool,
    deleting: bool,
    tick: usize,
    size: (u16, u16),
    load_task: Option<AbortHandle>,
}

impl ListPage {
    pub fn new(cx: &Cx, client: Arc<Client>, source: Source) -> Self {
        let mut page = Self {
            id: new_id(),
            client,
            source,
            state: State::Loading,
            entries: Vec::new(),
            page: 1,
            total_pages: 0,
            cursor: 0,
            offset: 0,
            details: Details::default(),
            detail_open: false,
            deleting: false,
            tick: 0,
            size: (cx.width, cx.height),
            load_task: None,
        };
        page.load(cx, 1);
        page
    }

    fn load(&mut self, cx: &Cx, page: u32) {
        if let Some(handle) = self.load_task.take() {
            handle.abort();
        }
        self.state = State::Loading;
        self.detail_open = false;
        let client = self.client.clone();
        let source = self.source.clone();
        self.load_task = Some(cx.spawn(self.id, async move {
            TaskMsg::Books {
                page,
                result: fetch(&client, &source, page).await.map_err(Arc::new),
            }
        }));
    }

    fn selected_ref(&self) -> Option<String> {
        self.entries
            .get(self.cursor)
            .map(|e| e.book.composite_id())
            .filter(|r| !r.is_empty())
    }

    /// 选中的书：列表里的数据为底，详情响应里非空的字段覆盖它（对应 Go 的 `bookDetailState.book`）。
    fn selected_book(&self) -> Option<Book> {
        let entry = self.entries.get(self.cursor)?;
        let mut book = entry.book.clone();
        if let Some(detail) = self.details.cache.get(&entry.book.composite_id()) {
            merge_detail(&mut book, detail);
        }
        Some(book)
    }

    fn schedule_detail(&mut self) {
        self.details.due = self
            .selected_ref()
            .map(|r| (r, Instant::now() + DETAIL_DEBOUNCE));
    }

    fn feed_rows(&self) -> usize {
        feed_rows(self.size.0, self.size.1)
    }

    fn ensure_cursor_visible(&mut self) {
        self.offset = visible_offset(
            self.offset,
            self.cursor,
            self.entries.len(),
            self.feed_rows(),
        );
    }

    fn move_cursor(&mut self, to: usize) {
        let to = to.min(self.entries.len().saturating_sub(1));
        if to != self.cursor {
            self.cursor = to;
            self.ensure_cursor_visible();
            self.schedule_detail();
        }
    }

    fn position_label(&self) -> String {
        if self.entries.is_empty() {
            String::new()
        } else {
            format!(
                "Book {} of {}",
                self.cursor.min(self.entries.len() - 1) + 1,
                self.entries.len()
            )
        }
    }

    fn status_line(&self, width: usize) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.source.paged() && !self.entries.is_empty() {
            parts.push(page_label(self.page, self.total_pages));
        }
        parts.push(self.position_label());
        if let Some(entry) = self.entries.get(self.cursor) {
            if !entry.note.is_empty() {
                parts.push(entry.note.clone());
            }
        }
        let mut status = join_status(&parts);
        // 追加当前筛选条件，但只在还剩至少 12 格时（更窄就丢掉）。
        if let Source::Search { opts, .. } = &self.source {
            let summary = search_form::summarize(opts);
            if !summary.is_empty() {
                let room = width.saturating_sub(text::width(&status) + 3);
                if room >= 12 {
                    status = format!("{status} · {}", text::truncate(&summary, room));
                }
            }
        }
        status
    }

    fn help_line(&self, width: usize) -> String {
        let exit = "q back";
        let search = matches!(self.source, Source::Search { .. });
        let history = matches!(self.source, Source::History);
        let mut help = if self.source.paged() {
            "↑/↓ select · ←/→ page".to_string()
        } else {
            "↑/↓ select · PgUp/PgDn scroll".to_string()
        };
        if search {
            help.push_str(" · Ctrl+F filters");
        }
        help.push_str(" · i details · enter download");
        if history {
            help.push_str(" · x delete");
        }
        help.push_str(&format!(" · {exit}"));
        if width < 70 {
            help = format!(
                "↑↓ · enter{}{} · {exit}",
                if search { " · ^F" } else { "" },
                if history { " · x" } else { "" }
            );
        }
        if text::width(&help) > width && width >= 70 {
            help = help
                .replace("PgUp/PgDn scroll · ", "")
                .replace(" select", "")
                .replace(" page", "");
        }
        if text::width(&help) > width {
            help = format!("↑↓ enter {exit}");
        }
        help
    }
}

async fn fetch(client: &Client, source: &Source, page: u32) -> Result<BookPage, AppError> {
    let to_entries = |books: Vec<Book>| {
        books
            .into_iter()
            .map(|book| Entry {
                book,
                note: String::new(),
            })
            .collect::<Vec<_>>()
    };
    Ok(match source {
        Source::Search { query, opts } => {
            let r = client
                .search(query, page, SEARCH_PAGE_SIZE, Some(opts))
                .await?;
            BookPage {
                entries: to_entries(r.books),
                page: r.page.max(1),
                total_pages: r.total_pages,
            }
        }
        Source::Favorites => {
            let r = client.saved_books(page).await?;
            BookPage {
                entries: to_entries(r.books),
                page: r.page.max(1),
                total_pages: r.total_pages,
            }
        }
        Source::Recommended => BookPage {
            entries: to_entries(client.recommended_books().await?),
            page: 1,
            total_pages: 0,
        },
        Source::MostPopular => BookPage {
            entries: to_entries(client.most_popular_books().await?),
            page: 1,
            total_pages: 0,
        },
        Source::History => {
            let r = client.download_history(page).await?;
            BookPage {
                entries: r.items.into_iter().map(history_entry).collect(),
                page: r.page.max(1),
                total_pages: r.total_pages,
            }
        }
    })
}

/// 历史条目 → 列表行：用历史响应自带的字段先填卡片，详情稍后再补；下载日期放进附注。
fn history_entry(item: DownloadHistoryItem) -> Entry {
    Entry {
        note: item.date.clone(),
        book: Book {
            id: item.id,
            hash: item.hash,
            name: item.name,
            authors: item.authors,
            url: item.url,
            download_url: item.download_url,
            extension: item.extension,
            size: item.size,
            isbn: item.isbn,
            isbn10: item.isbn10,
            isbn13: item.isbn13,
            ..Default::default()
        },
    }
}

fn merge_detail(base: &mut Book, detail: &Book) {
    if !detail.name.is_empty() {
        base.name = detail.name.clone();
    }
    if !detail.authors.is_empty() {
        base.authors = detail.authors.clone();
    }
    macro_rules! overlay {
        ($($field:ident),*) => { $( if !detail.$field.is_empty() { base.$field = detail.$field.clone(); } )* };
    }
    overlay!(
        cover,
        extension,
        size,
        year,
        edition,
        pages,
        language,
        publisher,
        categories,
        isbn,
        isbn10,
        isbn13,
        description
    );
}

pub fn page_label(page: u32, total: u32) -> String {
    if total > 0 {
        format!("Page {page} of {total}")
    } else {
        format!("Page {page}")
    }
}

pub fn join_status(parts: &[String]) -> String {
    parts
        .iter()
        .filter(|p| !p.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join(" · ")
}

/// 选中书籍卡片的总行数（含上下边框）。
pub fn card_rows(width: u16, height: u16) -> usize {
    let width = if width == 0 { 80 } else { width };
    if width < 78 {
        if height >= 24 {
            return 13;
        }
    } else if height >= 20 {
        return 11;
    }
    8
}

/// 列表区可显示几本：整页高度 - 卡片 - 标题/状态/空行/表头/提示。
pub fn feed_rows(width: u16, height: u16) -> usize {
    let height = if height == 0 { 24 } else { height } as usize;
    let card = card_rows(width, height as u16);
    let rows = if height >= 15 {
        height.saturating_sub(card + 6)
    } else {
        height.saturating_sub(card + 5)
    };
    rows.max(1)
}

/// 光标在可视范围内移动时保持视口不动。
pub fn visible_offset(offset: usize, cursor: usize, count: usize, rows: usize) -> usize {
    let offset = offset.min(count.saturating_sub(rows));
    if cursor < offset {
        cursor
    } else if cursor >= offset + rows {
        cursor + 1 - rows
    } else {
        offset
    }
}

/// 用整页（而不是选中行）测量列宽，滚动时列不会左右抖动；多余的格子先给内容，再考虑截断。
/// 返回 (标题列宽, 作者列宽, 列间距)；作者列宽为 0 表示放不下。
pub fn column_widths(
    width: usize,
    number_w: usize,
    title_need: usize,
    detail_need: usize,
) -> (usize, usize, usize) {
    let mut gap = 3;
    if 2 + number_w + 2 * gap + title_need + detail_need > width {
        gap = 2;
    }
    let available = width.saturating_sub(2 + number_w + 2 * gap).max(1);
    if title_need + detail_need <= available {
        return (title_need, detail_need, gap);
    }
    let title_min = title_need.min(16);
    let detail_min = detail_need.min(8);
    if available < title_min + detail_min {
        return (
            title_need.min(width.saturating_sub(2 + number_w + gap).max(1)),
            0,
            gap,
        );
    }
    // 先留出可读的作者列，偏向标题，再把剩余重新分配。
    let detail = detail_need.min(detail_min.max(available / 3));
    let title = title_need.min(available - detail);
    let detail = detail_need.min(available - title);
    (title, detail, gap)
}

/// 选中书籍的卡片：恰好 `card_rows` 行（含边框）。每本书保留同样的空间，选中项变化时列表不会跳动。
pub fn card_lines(book: &Book, width: usize, height: u16, th: &Theme) -> Vec<Line<'static>> {
    let rows = card_rows(width as u16, height);
    let inner = width.saturating_sub(6).max(1);
    let accent = bold(th.accent);
    let primary = fg(th.title);
    let muted = fg(th.muted);

    let join = |parts: &[String]| {
        parts
            .iter()
            .filter(|p| !p.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join(" · ")
    };
    let field = |label: &str, value: &str| -> String {
        let v = text::clean(value);
        if v.is_empty() {
            String::new()
        } else {
            format!("{label}: {v}")
        }
    };

    let mut content: Vec<(String, Style)> = Vec::new();
    let ext_color = fg(th.ext_color(&book.extension));
    let title = text::wrap(&text::clean(&book.name), inner);
    for i in 0..2 {
        let mut line = title.get(i).cloned().unwrap_or_default();
        if i == 1 && title.len() > 2 {
            line = format!(
                "{}…",
                text::truncate(&line, inner.saturating_sub(1)).trim_end_matches('…')
            );
        }
        content.push((line, accent));
    }
    content.push((
        text::truncate(&text::clean(&book.authors.join(", ")), inner),
        primary,
    ));

    let mut file = vec![book.extension.to_uppercase(), text::clean(&book.size)];
    if rows == 8 {
        file.push(text::clean(&book.year));
    }
    let file_line = text::truncate(&join(&file), inner);
    // 第 4 行（文件信息）开头的格式名用格式色；其余保持淡色。记下格式名的字符数，输出时拆成两段。
    let ext_len = if book.extension.is_empty() {
        0
    } else {
        file_line
            .chars()
            .take(book.extension.chars().count())
            .count()
    };
    content.push((file_line, muted));

    if rows == 8 {
        let lp = [text::clean(&book.language), text::clean(&book.publisher)];
        content.push((text::truncate(&join(&lp), inner), muted));
    } else {
        let category = field("Categories", &book.categories);
        if width < 78 {
            content.push((
                text::truncate(
                    &join(&[
                        field("Year", &book.year),
                        field("Ed", &book.edition),
                        text::clean(&book.pages),
                    ]),
                    inner,
                ),
                muted,
            ));
            content.push((
                text::truncate(
                    &join(&[text::clean(&book.language), field("Pub", &book.publisher)]),
                    inner,
                ),
                muted,
            ));
            let wrapped = text::hard_wrap(&category, inner);
            for i in 0..2 {
                content.push((
                    text::truncate(wrapped.get(i).map_or("", String::as_str), inner),
                    muted,
                ));
            }
            content.push((
                text::truncate(&field("ISBN 10", &book.isbn10), inner),
                muted,
            ));
            content.push((
                text::truncate(&field("ISBN 13", &book.isbn13), inner),
                muted,
            ));
        } else {
            content.push((
                text::truncate(
                    &join(&[
                        field("Year", &book.year),
                        field("Edition", &book.edition),
                        field("Pages", &book.pages),
                    ]),
                    inner,
                ),
                muted,
            ));
            content.push((
                text::truncate(
                    &join(&[
                        field("Language", &book.language),
                        field("Publisher", &book.publisher),
                    ]),
                    inner,
                ),
                muted,
            ));
            content.push((text::truncate(&category, inner), muted));
            content.push((
                text::truncate(
                    &join(&[
                        field("ISBN 10", &book.isbn10),
                        field("ISBN 13", &book.isbn13),
                    ]),
                    inner,
                ),
                muted,
            ));
        }
    }
    content.push((
        text::truncate(&format!("ID: {}", book.composite_id()), inner),
        muted,
    ));

    // 内容行数 = 卡片行数 - 2（边框）；多出的丢弃，不足的补空行。
    content.resize(rows - 2, (String::new(), muted));
    let border = fg(th.accent);
    let inside = width.saturating_sub(2);
    let mut out = vec![Line::from(Span::styled(
        format!("╭{}╮", "─".repeat(inside)),
        border,
    ))];
    for (n, (line, style)) in content.into_iter().enumerate() {
        let body = text::pad(&format!(" {line}"), inside.saturating_sub(1));
        let mut spans = vec![Span::styled("│", border)];
        if n == 3 && ext_len > 0 {
            // 前导空格 + 格式名 用格式色，其余用原样式。
            let split: String = body.chars().take(1 + ext_len).collect();
            let rest: String = body.chars().skip(1 + ext_len).collect();
            spans.push(Span::styled(split, ext_color));
            spans.push(Span::styled(rest, style));
        } else {
            spans.push(Span::styled(body, style));
        }
        spans.push(Span::raw(" "));
        spans.push(Span::styled("│", border));
        out.push(Line::from(spans));
    }
    out.push(Line::from(Span::styled(
        format!("╰{}╯", "─".repeat(inside)),
        border,
    )));
    out
}

impl Page for ListPage {
    fn id(&self) -> ScreenId {
        self.id
    }

    fn opens_palette(&self) -> bool {
        true
    }

    fn on_resize(&mut self, cx: &Cx) {
        self.size = (cx.width, cx.height);
        self.ensure_cursor_visible();
    }

    fn on_key(&mut self, key: KeyEvent, cx: &Cx) -> Nav {
        self.size = (cx.width, cx.height);
        let name = keys::name(&key);
        match &self.state {
            State::Loading => {
                if matches!(name.as_str(), "esc" | "q" | "ctrl+c") {
                    if let Some(h) = self.load_task.take() {
                        h.abort();
                    }
                    return Nav::Pop;
                }
                return Nav::None;
            }
            State::Failed(err) => {
                return match name.as_str() {
                    "esc" | "q" | "ctrl+c" => Nav::Pop,
                    "r" => {
                        self.load(cx, self.page);
                        Nav::None
                    }
                    "d" if netfail::is_network(err) => {
                        Nav::SwitchDomain(self.source.resume_command())
                    }
                    "ctrl+f" if matches!(self.source, Source::Search { .. }) => {
                        self.open_filters(cx)
                    }
                    _ => Nav::None,
                };
            }
            State::Ready => {}
        }

        if self.detail_open {
            return match name.as_str() {
                "esc" | "i" | "q" | "ctrl+c" => {
                    self.detail_open = false;
                    Nav::None
                }
                "enter" => self.confirm_download(),
                _ => Nav::None,
            };
        }

        let rows = self.feed_rows();
        match name.as_str() {
            "esc" | "q" | "ctrl+c" => return Nav::Pop,
            "up" | "k" | "shift+tab" => self.move_cursor(self.cursor.saturating_sub(1)),
            "down" | "j" | "tab" => self.move_cursor(self.cursor + 1),
            "pgup" => self.move_cursor(self.cursor.saturating_sub(rows)),
            "pgdown" => self.move_cursor(self.cursor + rows),
            "home" => self.move_cursor(0),
            "end" => self.move_cursor(self.entries.len().saturating_sub(1)),
            "left" | "h" if self.source.paged() && self.page > 1 => {
                let page = self.page - 1;
                self.load(cx, page);
            }
            "right" | "l" if self.source.paged() && self.page < self.total_pages => {
                let page = self.page + 1;
                self.load(cx, page);
            }
            "i" if !self.entries.is_empty() => self.detail_open = true,
            "enter" => return self.confirm_download(),
            "ctrl+f" if matches!(self.source, Source::Search { .. }) => {
                return self.open_filters(cx);
            }
            "x" | "delete" if matches!(self.source, Source::History) && !self.deleting => {
                if let Some(book) = self.selected_book() {
                    return Nav::Push(Box::new(
                        ConfirmPage::new(
                            "Remove from download history?",
                            &book.name,
                            "Remove",
                            true,
                            Nav::Action(self.id, Action::DeleteSelected),
                        )
                        .id_line(&book.composite_id())
                        .note("The downloaded file is not deleted"),
                    ));
                }
            }
            _ => {}
        }
        Nav::None
    }

    fn on_tick(&mut self, now: Instant, cx: &Cx) -> Nav {
        self.tick = self.tick.wrapping_add(1);
        if let Some((key, due)) = self.details.due.clone() {
            if now >= due {
                self.details.due = None;
                let known = self.details.cache.contains_key(&key)
                    || self.details.pending.contains(&key)
                    || self.details.failed.contains(&key);
                if !known && matches!(self.state, State::Ready) {
                    self.details.pending.insert(key.clone());
                    let client = self.client.clone();
                    cx.spawn(self.id, async move {
                        let result = client
                            .fetch_book(&key)
                            .await
                            .map(Box::new)
                            .map_err(|e| Arc::new(AppError::from(e)));
                        TaskMsg::Detail { key, result }
                    });
                }
            }
        }
        Nav::None
    }

    fn on_task(&mut self, msg: TaskMsg, _cx: &Cx) -> Nav {
        match msg {
            TaskMsg::Books { page, result } => {
                self.load_task = None;
                match result {
                    Ok(books) => {
                        self.entries = books.entries;
                        self.page = if books.page == 0 { page } else { books.page };
                        self.total_pages = books.total_pages;
                        self.cursor = 0;
                        self.offset = 0;
                        self.state = State::Ready;
                        self.schedule_detail();
                    }
                    Err(e) => self.state = State::Failed(e),
                }
            }
            TaskMsg::Detail { key, result } => {
                // 结果按书的引用入缓存：即使用户已经移到别的书，晚到的响应也只更新它自己的那一格。
                self.details.pending.remove(&key);
                match result {
                    Ok(book) => {
                        self.details.cache.insert(key, *book);
                    }
                    Err(_) => {
                        self.details.failed.insert(key);
                    }
                }
            }
            TaskMsg::Deleted(result) => {
                self.deleting = false;
                return match result {
                    Ok(()) => {
                        if self.cursor < self.entries.len() {
                            self.entries.remove(self.cursor);
                        }
                        self.cursor = self.cursor.min(self.entries.len().saturating_sub(1));
                        self.ensure_cursor_visible();
                        self.schedule_detail();
                        Nav::success("Removed from download history")
                    }
                    Err(e) => Nav::error(format!(
                        "Could not remove: {}",
                        text::redact_urls(&text::clean(&e.to_string()))
                    )),
                };
            }
            _ => {}
        }
        Nav::None
    }

    fn on_action(&mut self, action: Action, cx: &Cx) -> Nav {
        match action {
            Action::DownloadSelected => match self.selected_book() {
                Some(book) => Nav::Push(Box::new(DirPicker::for_download(
                    self.client.clone(),
                    &book,
                ))),
                None => Nav::None,
            },
            Action::DeleteSelected => {
                let Some(r) = self.selected_ref() else {
                    return Nav::None;
                };
                self.deleting = true;
                let client = self.client.clone();
                cx.spawn(self.id, async move {
                    TaskMsg::Deleted(
                        client
                            .delete_download_history(&r)
                            .await
                            .map_err(|e| Arc::new(AppError::from(e))),
                    )
                });
                Nav::None
            }
            _ => Nav::None,
        }
    }

    fn on_close(&mut self) {
        if let Some(h) = self.load_task.take() {
            h.abort();
        }
    }

    fn render(&self, f: &mut Frame, area: Rect, th: &Theme) {
        widgets::paint_background(f, area, th);
        let (w, h) = (area.width as usize, area.height);
        let muted = fg(th.muted);
        if area.width < 30 || h < 14 {
            widgets::lines(
                f,
                area,
                vec![Line::from(Span::styled(
                    text::truncate("Enlarge terminal · q back", w.max(1)),
                    muted,
                ))],
            );
            return;
        }
        let title_line = Line::from(Span::styled(
            text::truncate(&self.source.title(), w),
            bold(th.accent),
        ));
        let mut lines: Vec<Line<'static>> = Vec::new();

        match &self.state {
            State::Loading => {
                let (verb, filters) = match &self.source {
                    Source::Search { opts, .. } => ("Searching…", search_form::summarize(opts)),
                    _ => ("Loading…", String::new()),
                };
                lines.push(title_line);
                lines.push(Line::raw(""));
                lines.push(Line::from(Span::styled(
                    format!("{} {verb}", widgets::spinner(self.tick)),
                    fg(th.accent),
                )));
                if !filters.is_empty() {
                    lines.push(Line::from(Span::styled(text::truncate(&filters, w), muted)));
                }
                lines.push(Line::raw(""));
                lines.push(Line::from(Span::styled("q back", muted)));
            }
            State::Failed(err) => {
                let view = netfail::load_error(err, w, true, "Could not load", th);
                lines.push(title_line);
                lines.push(Line::from(Span::styled(
                    text::truncate(&view.subtitle, w),
                    muted,
                )));
                lines.push(Line::raw(""));
                lines.extend(view.lines);
                lines.push(Line::raw(""));
                let mut bindings = view.bindings.clone();
                if matches!(self.source, Source::Search { .. }) {
                    bindings.insert(bindings.len() - 1, ("ctrl+f", "filters"));
                }
                lines.push(widgets::hints(&bindings, w, th));
            }
            State::Ready if self.entries.is_empty() => {
                lines.push(title_line);
                lines.push(Line::from(Span::styled(
                    text::truncate(&self.status_line(w), w),
                    muted,
                )));
                if let Source::Search { opts, .. } = &self.source {
                    lines.push(Line::from(Span::styled(
                        "No books found for this search.",
                        fg(th.title),
                    )));
                    let active = search_form::summarize(opts);
                    if active.is_empty() {
                        lines.push(Line::from(Span::styled(
                            "Try another title, author, or ISBN.",
                            muted,
                        )));
                    } else {
                        lines.push(Line::from(Span::styled(
                            text::truncate(&format!("Active filters: {active}"), w),
                            muted,
                        )));
                        lines.push(Line::from(Span::styled(
                            "Try loosening them, or another title, author, or ISBN.",
                            muted,
                        )));
                    }
                    lines.push(Line::raw(""));
                    lines.push(Line::from(Span::styled("Ctrl+F filters · q back", muted)));
                } else {
                    lines.push(Line::from(Span::styled("No books found.", fg(th.title))));
                    lines.push(Line::raw(""));
                    lines.push(Line::from(Span::styled("q back", muted)));
                }
            }
            State::Ready if self.detail_open => {
                let Some(book) = self.selected_book() else {
                    return;
                };
                lines.push(Line::from(Span::styled("Book details", bold(th.accent))));
                lines.push(Line::raw(""));
                lines.extend(card_lines(&book, w, h, th));
                let description = text::clean(&book.description);
                if !description.is_empty() {
                    lines.push(Line::raw(""));
                    let room = (h as usize).saturating_sub(lines.len() + 3);
                    let wrapped = text::wrap(&description, w);
                    let truncated = wrapped.len() > room;
                    for (i, l) in wrapped.into_iter().take(room).enumerate() {
                        let l = if truncated && i + 1 == room {
                            text::truncate(&format!("{l}…"), w)
                        } else {
                            l
                        };
                        lines.push(Line::from(Span::styled(l, fg(th.title))));
                    }
                }
                lines.push(Line::raw(""));
                lines.push(Line::from(Span::styled("Enter download · Esc back", muted)));
            }
            State::Ready => {
                let count = self.feed_rows();
                lines.push(title_line);
                lines.push(Line::from(Span::styled(
                    text::truncate(&self.status_line(w), w),
                    muted,
                )));
                if let Some(book) = self.selected_book() {
                    lines.extend(card_lines(&book, w, h, th));
                }
                lines.push(Line::raw(""));

                let cursor = self.cursor.min(self.entries.len() - 1);
                let start = visible_offset(self.offset, cursor, self.entries.len(), count);
                let end = (start + count).min(self.entries.len());
                let number_w = self.entries.len().to_string().len();
                let author_of = |b: &Book| text::clean(&b.authors.join(", "));
                let title_need = self
                    .entries
                    .iter()
                    .map(|e| text::width(&text::clean(&e.book.name)))
                    .max()
                    .unwrap_or(0)
                    .max("Title".len());
                let detail_need = self
                    .entries
                    .iter()
                    .map(|e| text::width(&author_of(&e.book)))
                    .max()
                    .unwrap_or(0)
                    .max("Author".len());
                let (title_w, author_w, gap_w) =
                    column_widths(w, number_w, title_need, detail_need);
                let gap = " ".repeat(gap_w);
                let row = |number: &str, title: &str, author: &str| -> String {
                    let mut s = format!(
                        "{}{number}{gap}{}",
                        " ".repeat(number_w.saturating_sub(text::width(number))),
                        text::fit(&text::clean(title), title_w)
                    );
                    if author_w > 0 {
                        s.push_str(&format!(
                            "{gap}{}",
                            text::fit(&text::clean(author), author_w)
                        ));
                    }
                    s
                };
                lines.push(Line::from(Span::styled(
                    text::fit(&format!("  {}", row("#", "Title", "Author")), w),
                    muted,
                )));
                for (i, e) in self
                    .entries
                    .iter()
                    .enumerate()
                    .skip(start)
                    .take(end - start)
                {
                    let label = row(&(i + 1).to_string(), &e.book.name, &author_of(&e.book));
                    lines.push(widgets::list_row(&label, i == cursor, w, th));
                }
                for _ in 0..count.saturating_sub(end - start) {
                    lines.push(Line::raw(""));
                }
                if h >= 15 {
                    lines.push(Line::raw(""));
                }
                lines.push(Line::from(Span::styled(
                    text::truncate(&self.help_line(w), w),
                    muted,
                )));
            }
        }
        widgets::lines(f, area, lines);
    }
}

impl ListPage {
    fn confirm_download(&self) -> Nav {
        let Some(book) = self.selected_book() else {
            return Nav::None;
        };
        Nav::Push(Box::new(
            ConfirmPage::new(
                "Download this book?",
                &book.name,
                "Download",
                false,
                Nav::Action(self.id, Action::DownloadSelected),
            )
            .id_line(&book.composite_id())
            .note(
                &[book.extension.to_uppercase(), book.size.clone()]
                    .iter()
                    .filter(|s| !s.is_empty())
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" · "),
            ),
        ))
    }

    /// Ctrl+F：用当前查询和筛选重新打开搜索表单，提交后替换这一页。
    fn open_filters(&self, _cx: &Cx) -> Nav {
        let Source::Search { query, opts } = &self.source else {
            return Nav::None;
        };
        Nav::Push(Box::new(SearchFormPage::new(
            query,
            opts.clone(),
            Some(self.client.clone()),
            true,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{ctrl, key};
    use crate::theme::{DEFAULT_THEME, named_theme};
    use crate::widgets::testing::{draw, screen_text};
    use crossterm::event::KeyCode;
    use tokio::sync::mpsc::unbounded_channel;

    fn th() -> Theme {
        named_theme(DEFAULT_THEME).unwrap()
    }

    fn cx_sized(width: u16, height: u16) -> Cx {
        let (tx, _rx) = unbounded_channel();
        Cx {
            tx,
            client: None,
            width,
            height,
        }
    }

    fn book(i: usize) -> Book {
        Book {
            id: i.to_string(),
            hash: format!("h{i}"),
            name: format!("Book number {i}"),
            authors: vec![format!("Author {i}")],
            extension: "epub".into(),
            size: "1.5 MB".into(),
            year: "2001".into(),
            language: "english".into(),
            publisher: "Pub".into(),
            categories: "Fiction".into(),
            isbn10: "0123456789".into(),
            isbn13: "9780123456789".into(),
            ..Default::default()
        }
    }

    /// 构造一个不发请求的就绪页：直接塞数据，避免依赖网络。
    fn ready(source: Source, n: usize, size: (u16, u16)) -> ListPage {
        ListPage {
            id: 1,
            client: Arc::new(Client::builder().build().unwrap()),
            source,
            state: State::Ready,
            entries: (0..n)
                .map(|i| Entry {
                    book: book(i),
                    note: String::new(),
                })
                .collect(),
            page: 1,
            total_pages: 3,
            cursor: 0,
            offset: 0,
            details: Details::default(),
            detail_open: false,
            deleting: false,
            tick: 0,
            size,
            load_task: None,
        }
    }

    // —— 布局规则 ——

    #[test]
    fn card_height_follows_width_and_height_thresholds() {
        assert_eq!(card_rows(100, 30), 11);
        assert_eq!(card_rows(78, 20), 11);
        assert_eq!(card_rows(78, 19), 8);
        assert_eq!(card_rows(77, 24), 13);
        assert_eq!(card_rows(30, 24), 13);
        assert_eq!(card_rows(77, 23), 8);
        assert_eq!(card_rows(80, 24), 11);
    }

    #[test]
    fn feed_rows_leave_exactly_the_documented_chrome() {
        // 80x24：卡片 11 + 标题/状态/空行/表头/空行/提示 = 6。
        assert_eq!(feed_rows(80, 24), 24 - 11 - 6);
        // 高度 14 时省掉底部空行（5 而不是 6），保住一本书的位置。
        assert_eq!(feed_rows(80, 14), 14 - 8 - 5);
        assert_eq!(feed_rows(80, 15), 15 - 8 - 6);
        assert!(feed_rows(10, 3) >= 1, "永远至少一行");
    }

    #[test]
    fn rendered_page_fills_exactly_the_planned_rows_at_every_size() {
        // feed_rows 与实际绘制必须一致：这是 Go 里 TestBookListSpacingMatchesSearchAcrossPages 防的回归。
        let th = th();
        for (w, h) in [
            (80u16, 24u16),
            (100, 30),
            (60, 24),
            (60, 20),
            (80, 15),
            (80, 14),
            (120, 40),
        ] {
            let page = ready(
                Source::Search {
                    query: "q".into(),
                    opts: SearchOptions::default(),
                },
                60,
                (w, h),
            );
            let out = draw(w, h, |f| page.render(f, f.area(), &th));
            let numbered = out
                .iter()
                .filter(|l| {
                    l.trim_start_matches(['>', ' '])
                        .starts_with(|c: char| c.is_ascii_digit())
                })
                .count();
            assert_eq!(numbered, feed_rows(w, h), "{w}x{h}: 实际显示 {numbered} 行");
            // 底部提示必须在最后一个有内容的行，不能被挤出屏幕。
            let last = out.iter().rposition(|l| !l.is_empty()).unwrap();
            assert!(
                out[last].contains("q back") || out[last].contains("enter"),
                "{w}x{h}: 最后一行是 {:?}",
                out[last]
            );
        }
    }

    #[test]
    fn too_small_terminals_ask_to_enlarge() {
        let th = th();
        for (w, h) in [(29u16, 30u16), (80, 13)] {
            let page = ready(Source::Favorites, 3, (w, h));
            let screen = screen_text(&draw(w, h, |f| page.render(f, f.area(), &th)));
            assert!(screen.contains("Enlarge terminal"), "{w}x{h}");
        }
    }

    #[test]
    fn visible_offset_keeps_the_viewport_still_inside_the_window() {
        assert_eq!(visible_offset(0, 3, 50, 10), 0, "光标在窗口内：不动");
        assert_eq!(visible_offset(0, 10, 50, 10), 1, "刚越过下沿：只滚一行");
        assert_eq!(visible_offset(5, 2, 50, 10), 2, "越过上沿");
        assert_eq!(visible_offset(40, 49, 50, 10), 40);
        assert_eq!(visible_offset(99, 0, 5, 10), 0, "偏移被限制在内容范围内");
    }

    #[test]
    fn column_widths_spend_spare_room_on_content_then_truncate() {
        let (t, a, g) = column_widths(100, 2, 20, 15);
        assert_eq!((t, a, g), (20, 15, 3));
        let (t, a, _) = column_widths(40, 2, 60, 30);
        assert!(t >= 16 && a >= 8, "标题与作者都保留可读宽度: {t} {a}");
        assert!(2 + 2 + 2 * 2 + t + a <= 40 + 2, "不超宽");
        let (_, a, _) = column_widths(20, 2, 60, 30);
        assert_eq!(a, 0, "放不下作者列时只留标题");
    }

    // —— 卡片 ——

    #[test]
    fn card_has_exactly_the_reserved_number_of_rows() {
        let th = th();
        for (w, h, rows) in [
            (100usize, 30u16, 11usize),
            (60, 30, 13),
            (60, 20, 8),
            (100, 18, 8),
        ] {
            assert_eq!(card_lines(&book(1), w, h, &th).len(), rows, "{w}x{h}");
            // 缺失字段也不改变行数。
            assert_eq!(card_lines(&Book::default(), w, h, &th).len(), rows);
        }
    }

    #[test]
    fn card_lines_never_exceed_the_width() {
        let th = th();
        let mut b = book(1);
        b.name = "一本非常非常长的中文书名".repeat(5);
        b.authors = vec!["作者甲".into(), "作者乙".into()];
        for w in [30usize, 45, 77, 78, 120] {
            for line in card_lines(&b, w, 30, &th) {
                let width: usize = line.spans.iter().map(|s| text::width(&s.content)).sum();
                assert_eq!(width, w, "w={w} line={line:?}");
            }
        }
    }

    #[test]
    fn card_shows_the_id_and_metadata() {
        let th = th();
        let text_of = |lines: Vec<Line<'static>>| {
            lines
                .iter()
                .map(|l| {
                    l.spans
                        .iter()
                        .map(|s| s.content.to_string())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let big = text_of(card_lines(&book(7), 100, 30, &th));
        for want in [
            "Book number 7",
            "Author 7",
            "EPUB",
            "1.5 MB",
            "Year: 2001",
            "Language: english",
            "ISBN 10: 0123456789",
            "ID: 7:h7",
        ] {
            assert!(big.contains(want), "missing {want:?}\n{big}");
        }
        let small = text_of(card_lines(&book(7), 60, 20, &th)); // 8 行：年份并入文件行
        assert!(small.contains("EPUB · 1.5 MB · 2001"), "{small}");
        assert!(!small.contains("ISBN"), "8 行卡片不显示 ISBN");
    }

    #[test]
    fn long_titles_wrap_to_two_lines_then_ellipsize() {
        let th = th();
        let mut b = book(1);
        b.name = "word ".repeat(60);
        let lines = card_lines(&b, 60, 30, &th);
        let second: String = lines[2]
            .spans
            .iter()
            .map(|s| s.content.to_string())
            .collect();
        assert!(second.contains('…'), "{second:?}");
    }

    // —— 详情合并与缓存 ——

    #[test]
    fn detail_overlays_only_non_empty_fields() {
        let mut base = book(1);
        base.publisher = "List Pub".into();
        let detail = Book {
            year: "1999".into(),
            publisher: String::new(),
            pages: "320".into(),
            description: "About".into(),
            ..Default::default()
        };
        merge_detail(&mut base, &detail);
        assert_eq!(base.year, "1999", "详情的非空字段覆盖列表");
        assert_eq!(base.publisher, "List Pub", "详情为空则保留列表里的值");
        assert_eq!(base.pages, "320");
        assert_eq!(base.description, "About");
        assert_eq!(base.name, "Book number 1");
    }

    #[test]
    fn late_detail_for_another_book_does_not_replace_the_selected_card() {
        let mut page = ready(Source::Favorites, 3, (80, 24));
        page.move_cursor(2);
        let late = Book {
            name: "WRONG".into(),
            year: "1111".into(),
            ..Default::default()
        };
        page.on_task(
            TaskMsg::Detail {
                key: "0:h0".into(),
                result: Ok(Box::new(late)),
            },
            &cx_sized(80, 24),
        );
        let selected = page.selected_book().unwrap();
        assert_eq!(selected.name, "Book number 2");
        assert_eq!(selected.year, "2001", "旧书的响应只进它自己的缓存");
        assert!(page.details.cache.contains_key("0:h0"));
    }

    #[test]
    fn failed_detail_is_remembered_and_the_list_data_stays() {
        let mut page = ready(Source::Favorites, 2, (80, 24));
        let err = Arc::new(AppError::Client(zlib_core::ClientError::SessionExpired));
        page.on_task(
            TaskMsg::Detail {
                key: "0:h0".into(),
                result: Err(err),
            },
            &cx_sized(80, 24),
        );
        assert!(page.details.failed.contains("0:h0"));
        assert_eq!(page.selected_book().unwrap().name, "Book number 0");
    }

    #[test]
    fn moving_the_selection_schedules_a_debounced_detail_fetch() {
        let mut page = ready(Source::Favorites, 5, (80, 24));
        page.details.due = None;
        page.on_key(key(KeyCode::Down), &cx_sized(80, 24));
        let (key_ref, due) = page.details.due.clone().expect("应排期");
        assert_eq!(key_ref, "1:h1");
        assert!(due > Instant::now(), "有防抖延迟，不会立刻发请求");
    }

    // —— 导航与按键 ——

    #[test]
    fn cursor_stops_at_the_edges() {
        let mut page = ready(Source::Favorites, 3, (80, 24));
        let cx = cx_sized(80, 24);
        page.on_key(key(KeyCode::Up), &cx);
        assert_eq!(page.cursor, 0);
        for _ in 0..10 {
            page.on_key(key(KeyCode::Down), &cx);
        }
        assert_eq!(page.cursor, 2);
        page.on_key(key(KeyCode::Home), &cx);
        assert_eq!(page.cursor, 0);
        page.on_key(key(KeyCode::End), &cx);
        assert_eq!(page.cursor, 2);
    }

    #[test]
    fn pgdn_scrolls_by_the_visible_row_count() {
        let mut page = ready(Source::Favorites, 100, (80, 24));
        page.on_key(key(KeyCode::PageDown), &cx_sized(80, 24));
        assert_eq!(page.cursor, feed_rows(80, 24));
        assert!(page.cursor < page.offset + feed_rows(80, 24));
    }

    #[test]
    fn enter_opens_the_download_confirmation_and_i_opens_details() {
        let mut page = ready(Source::Favorites, 3, (80, 24));
        assert!(matches!(
            page.on_key(key(KeyCode::Enter), &cx_sized(80, 24)),
            Nav::Push(_)
        ));
        page.on_key(key(KeyCode::Char('i')), &cx_sized(80, 24));
        assert!(page.detail_open);
        page.on_key(key(KeyCode::Esc), &cx_sized(80, 24));
        assert!(!page.detail_open, "Esc 先关详情而不是退出列表");
        assert!(matches!(
            page.on_key(key(KeyCode::Esc), &cx_sized(80, 24)),
            Nav::Pop
        ));
    }

    #[test]
    fn ctrl_f_is_offered_only_for_search_results() {
        let mut search = ready(
            Source::Search {
                query: "dune".into(),
                opts: SearchOptions::default(),
            },
            3,
            (80, 24),
        );
        assert!(matches!(
            search.on_key(ctrl('f'), &cx_sized(80, 24)),
            Nav::Push(_)
        ));
        let mut favorites = ready(Source::Favorites, 3, (80, 24));
        assert!(matches!(
            favorites.on_key(ctrl('f'), &cx_sized(80, 24)),
            Nav::None
        ));
        let screen = screen_text(&draw(80, 24, |f| favorites.render(f, f.area(), &th())));
        assert!(!screen.contains("Ctrl+F"), "其它列表没有筛选，底栏不该提示");
    }

    #[test]
    fn delete_is_offered_only_in_history_and_asks_for_confirmation() {
        let mut history = ready(Source::History, 3, (80, 24));
        assert!(matches!(
            history.on_key(key(KeyCode::Char('x')), &cx_sized(80, 24)),
            Nav::Push(_)
        ));
        let mut favorites = ready(Source::Favorites, 3, (80, 24));
        assert!(matches!(
            favorites.on_key(key(KeyCode::Char('x')), &cx_sized(80, 24)),
            Nav::None
        ));
    }

    #[test]
    fn paging_keys_only_work_on_paged_sources_and_within_bounds() {
        let mut recommended = ready(Source::Recommended, 3, (80, 24));
        recommended.on_key(key(KeyCode::Right), &cx_sized(80, 24));
        assert!(
            matches!(recommended.state, State::Ready),
            "推荐没有分页，→ 不触发加载"
        );
        let mut last = ready(Source::Favorites, 3, (80, 24));
        last.page = 3;
        last.total_pages = 3;
        last.on_key(key(KeyCode::Right), &cx_sized(80, 24));
        assert!(matches!(last.state, State::Ready), "最后一页不再往后翻");
        let mut first = ready(Source::Favorites, 3, (80, 24));
        first.on_key(key(KeyCode::Left), &cx_sized(80, 24));
        assert!(matches!(first.state, State::Ready), "第一页不再往前翻");
    }

    #[test]
    fn deleting_removes_the_entry_and_keeps_the_cursor_in_range() {
        let mut page = ready(Source::History, 3, (80, 24));
        page.move_cursor(2);
        let nav = page.on_task(TaskMsg::Deleted(Ok(())), &cx_sized(80, 24));
        assert_eq!(page.entries.len(), 2);
        assert_eq!(page.cursor, 1);
        assert!(matches!(nav, Nav::Notice(crate::page::Tone::Success, _)));
    }

    #[test]
    fn failed_delete_keeps_the_entry_and_reports_the_error() {
        let mut page = ready(Source::History, 3, (80, 24));
        let err = Arc::new(AppError::Client(zlib_core::ClientError::EapiRejected(
            "nope".into(),
        )));
        let nav = page.on_task(TaskMsg::Deleted(Err(err)), &cx_sized(80, 24));
        assert_eq!(page.entries.len(), 3);
        assert!(matches!(nav, Nav::Notice(crate::page::Tone::Error, _)));
    }

    // —— 渲染的各状态 ——

    #[test]
    fn status_shows_page_position_and_history_date() {
        let mut page = ready(Source::History, 50, (100, 30));
        page.total_pages = 10;
        page.cursor = 4;
        page.entries[4].note = "2026-12-01".into();
        let status = page.status_line(100);
        assert_eq!(status, "Page 1 of 10 · Book 5 of 50 · 2026-12-01");
    }

    #[test]
    fn feeds_without_pages_show_only_the_book_position() {
        let page = ready(Source::Recommended, 7, (100, 30));
        assert_eq!(page.status_line(100), "Book 1 of 7");
    }

    #[test]
    fn active_filters_are_appended_only_when_there_is_room() {
        let opts = SearchOptions {
            exact: true,
            from_year: Some(2000),
            ..Default::default()
        };
        let page = ready(
            Source::Search {
                query: "dune".into(),
                opts,
            },
            5,
            (100, 30),
        );
        assert!(page.status_line(100).contains("exact"));
        let narrow = page.status_line(30);
        assert!(
            !narrow.contains("exact"),
            "不足 12 格时丢弃筛选摘要: {narrow:?}"
        );
    }

    #[test]
    fn empty_search_lists_active_filters_and_offers_to_edit_them() {
        let opts = SearchOptions {
            exact: true,
            ..Default::default()
        };
        let mut page = ready(
            Source::Search {
                query: "zzzz".into(),
                opts,
            },
            0,
            (80, 24),
        );
        page.entries.clear();
        let screen = screen_text(&draw(80, 24, |f| page.render(f, f.area(), &th())));
        assert!(screen.contains("No books found for this search."));
        assert!(screen.contains("Active filters: exact"));
        assert!(screen.contains("Ctrl+F filters"));
    }

    #[test]
    fn loading_shows_the_spinner_with_active_filters() {
        let opts = SearchOptions {
            exact: true,
            ..Default::default()
        };
        let mut page = ready(
            Source::Search {
                query: "x".into(),
                opts,
            },
            0,
            (80, 24),
        );
        page.state = State::Loading;
        let screen = screen_text(&draw(80, 24, |f| page.render(f, f.area(), &th())));
        assert!(screen.contains("Searching…") && screen.contains("exact"));
    }

    #[test]
    fn connection_failure_shows_recovery_keys_and_resumes_the_same_search() {
        let err = Arc::new(AppError::Client(zlib_core::ClientError::RedirectLoop));
        let mut page = ready(
            Source::Search {
                query: "dune".into(),
                opts: SearchOptions::default(),
            },
            0,
            (80, 24),
        );
        page.state = State::Failed(err);
        let screen = screen_text(&draw(80, 24, |f| page.render(f, f.area(), &th())));
        assert!(
            screen.contains("d domain")
                && screen.contains("r retry")
                && screen.contains("esc back"),
            "{screen}"
        );
        match page.on_key(key(KeyCode::Char('d')), &cx_sized(80, 24)) {
            Nav::SwitchDomain(cmd) => assert_eq!(cmd, "/search dune"),
            _ => panic!("expected SwitchDomain"),
        }
    }

    #[test]
    fn non_network_failure_has_no_domain_key() {
        let err = Arc::new(AppError::Client(zlib_core::ClientError::SessionExpired));
        let mut page = ready(Source::Favorites, 0, (80, 24));
        page.state = State::Failed(err);
        assert!(matches!(
            page.on_key(key(KeyCode::Char('d')), &cx_sized(80, 24)),
            Nav::None
        ));
    }

    #[test]
    fn details_view_shows_the_card_and_wrapped_description() {
        let mut page = ready(Source::Favorites, 2, (100, 30));
        page.detail_open = true;
        page.details.cache.insert(
            "0:h0".into(),
            Book {
                description: "A sweeping desert epic about spice and power.".into(),
                ..Default::default()
            },
        );
        let screen = screen_text(&draw(100, 30, |f| page.render(f, f.area(), &th())));
        assert!(
            screen.contains("Book details")
                && screen.contains("desert epic")
                && screen.contains("Enter download")
        );
    }

    #[test]
    fn history_entry_carries_the_date_and_isbns_from_the_list_response() {
        let item = DownloadHistoryItem {
            id: "5".into(),
            hash: "h".into(),
            name: "N".into(),
            date: "2026-01-02".into(),
            isbn13: "9780000000002".into(),
            extension: "pdf".into(),
            ..Default::default()
        };
        let entry = history_entry(item);
        assert_eq!(entry.note, "2026-01-02");
        assert_eq!(entry.book.isbn13, "9780000000002");
        assert_eq!(entry.book.composite_id(), "5:h");
    }

    #[test]
    fn rendering_never_panics_across_sizes_and_states() {
        let th = th();
        for (w, h) in [
            (1u16, 1u16),
            (29, 13),
            (30, 14),
            (31, 14),
            (77, 24),
            (78, 20),
            (200, 60),
        ] {
            for n in [0usize, 1, 3, 200] {
                let mut page = ready(
                    Source::Search {
                        query: "q".into(),
                        opts: SearchOptions::default(),
                    },
                    n,
                    (w, h),
                );
                page.cursor = n.saturating_sub(1);
                draw(w, h, |f| page.render(f, f.area(), &th));
                page.detail_open = true;
                draw(w, h, |f| page.render(f, f.area(), &th));
            }
        }
    }
}
