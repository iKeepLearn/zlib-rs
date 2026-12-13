//! 下载目录选择：居中对话框盖在书单上。对应 Go 的 `downloadDirectoryModel` + 目录浏览器。
//!
//! 对话框按钮：`Download here` 使用显示的目录，`Choose another folder` 打开浏览器。
//! 浏览器：Enter 进入文件夹，← 回到上级（并停在刚离开的那个文件夹上），Space 选定当前文件夹，
//! `/` 或 `e` 手输路径，Esc 返回对话框。下载场景里 Esc 表示“就用显示的目录”（用户已确认要下载），
//! Ctrl+C 取消；设置场景里 Esc/Ctrl+C 都是取消——没有明确确认就不改设置。
//! 这里选的目录只用于这一次下载，不会写入配置；只有设置场景才会保存。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crossterm::event::KeyEvent;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use zlib_app::{AppContext, AppError};
use zlib_eapi::{Book, Client};

use crate::input::TextInput;
use crate::keys;
use crate::page::{Cx, Nav, Page, ScreenId, TaskMsg, new_id};
use crate::pages::download::DownloadPage;
use crate::text;
use crate::theme::Theme;
use crate::widgets::{self, bold, fg, list_row};

enum Target {
    Download {
        client: Arc<Client>,
        book_ref: String,
        title: String,
    },
    /// 设置默认下载目录。
    Setting,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Dialog,
    Browse,
    Edit,
}

pub struct DirPicker {
    id: ScreenId,
    target: Target,
    dir: PathBuf,
    mode: Mode,
    /// Dialog 里的焦点：0 主操作，1 选择其它文件夹。
    focus: usize,
    cwd: PathBuf,
    folders: Vec<String>,
    cursor: usize,
    offset: usize,
    input: TextInput,
    error: Option<String>,
    saving: bool,
    /// 家目录（用来展开输入框里的 `~`），创建时取自应用上下文。
    home: Option<PathBuf>,
}

/// 初始目录：已保存的默认目录，否则当前工作目录，再不行 `.`。
fn initial_dir(app: &AppContext) -> PathBuf {
    app.settings()
        .download_dir()
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."))
}

/// 展开开头的 `~`，家目录由调用方给出（来自应用上下文）。
/// 找不到家目录时原样返回：宁可让后面的"目录不存在"报错，也不要猜一个目录。
fn expand_home(home: Option<&Path>, raw: &str) -> PathBuf {
    if raw == "~" {
        return home
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(raw));
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\"))
        && let Some(h) = home
    {
        return h.join(rest);
    }
    PathBuf::from(raw)
}

/// 列出 `dir` 下的子文件夹（不含隐藏目录），按不区分大小写的名字排序。
fn list_folders(dir: &Path) -> Result<Vec<String>, String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !n.starts_with('.'))
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    Ok(names)
}

impl DirPicker {
    fn base(app: &AppContext, target: Target) -> Self {
        let dir = initial_dir(app);
        Self::with_dir(target, dir, app.home_dir().map(Path::to_path_buf))
    }

    fn with_dir(target: Target, dir: PathBuf, home: Option<PathBuf>) -> Self {
        Self {
            id: new_id(),
            target,
            cwd: dir.clone(),
            input: TextInput::with_value(&dir.display().to_string()),
            dir,
            mode: Mode::Dialog,
            focus: 0,
            folders: Vec::new(),
            cursor: 0,
            offset: 0,
            error: None,
            saving: false,
            home,
        }
    }

    pub fn for_download(app: &AppContext, client: Arc<Client>, book: &Book) -> Self {
        Self::base(
            app,
            Target::Download {
                client,
                book_ref: book.composite_id(),
                title: book.name.clone(),
            },
        )
    }

    pub fn for_setting(app: &AppContext) -> Self {
        Self::base(app, Target::Setting)
    }

    #[cfg(test)]
    fn at(target_download: bool, dir: PathBuf) -> Self {
        let target = if target_download {
            Target::Download {
                client: Arc::new(Client::builder().build().unwrap()),
                book_ref: "1:h".into(),
                title: "Dune".into(),
            }
        } else {
            Target::Setting
        };
        Self::with_dir(target, dir, Some(PathBuf::from("/home/test")))
    }

    fn is_download(&self) -> bool {
        matches!(self.target, Target::Download { .. })
    }

    fn open_browser(&mut self) {
        self.cwd = self.dir.clone();
        self.reload_folders(None);
        self.mode = Mode::Browse;
    }

    /// 读取 cwd 的子文件夹；`select` 指定光标要停在哪个文件夹上（从子目录返回上级时用）。
    fn reload_folders(&mut self, select: Option<&str>) {
        match list_folders(&self.cwd) {
            Ok(folders) => {
                self.folders = folders;
                self.error = None;
            }
            Err(e) => {
                self.folders.clear();
                self.error = Some(format!("Cannot read this folder: {e}"));
            }
        }
        self.cursor = select
            .and_then(|s| self.folders.iter().position(|f| f == s))
            .unwrap_or(0);
        self.offset = 0;
    }

    fn accept(&mut self, cx: &Cx) -> Nav {
        match &self.target {
            Target::Download {
                client,
                book_ref,
                title,
            } => {
                let page = DownloadPage::start(
                    cx,
                    client.clone(),
                    book_ref.clone(),
                    title.clone(),
                    self.dir.clone(),
                );
                Nav::Replace(Box::new(page))
            }
            Target::Setting => {
                if self.saving {
                    return Nav::None;
                }
                self.saving = true;
                let dir = self.dir.clone();
                let app = cx.app.clone();
                cx.spawn(self.id, async move {
                    TaskMsg::DirSaved(app.settings().set_download_dir(&dir).map_err(Arc::new))
                });
                Nav::None
            }
        }
    }

    fn dialog_key(&mut self, name: &str, cx: &Cx) -> Nav {
        match name {
            "left" | "right" | "tab" | "shift+tab" | "h" | "l" => self.focus = 1 - self.focus,
            "enter" => {
                if self.focus == 0 {
                    return self.accept(cx);
                }
                self.open_browser();
            }
            "e" | "/" => {
                self.input.set_value(&self.dir.display().to_string());
                self.error = None;
                self.mode = Mode::Edit;
            }
            "esc" => {
                // 下载：Esc = 用显示的目录；设置：Esc = 取消。
                return if self.is_download() {
                    self.accept(cx)
                } else {
                    Nav::Pop
                };
            }
            "ctrl+c" => return Nav::Pop,
            _ => {}
        }
        Nav::None
    }

    fn browse_key(&mut self, name: &str, rows: usize) -> Nav {
        let count = self.folders.len();
        match name {
            "esc" | "q" => self.mode = Mode::Dialog,
            "ctrl+c" => return Nav::Pop,
            "up" | "k" => self.cursor = self.cursor.saturating_sub(1),
            "down" | "j" if count > 0 => self.cursor = (self.cursor + 1).min(count - 1),
            "pgup" => self.cursor = self.cursor.saturating_sub(rows),
            "pgdown" if count > 0 => self.cursor = (self.cursor + rows).min(count - 1),
            "home" => self.cursor = 0,
            "end" if count > 0 => self.cursor = count - 1,
            // 进入高亮的文件夹。
            "enter" | "right" | "l" => {
                if let Some(name) = self.folders.get(self.cursor) {
                    self.cwd = self.cwd.join(name);
                    self.reload_folders(None);
                }
            }
            // 回到上级，并让光标停在刚离开的文件夹上。
            "left" | "h" | "backspace" => {
                if let Some(parent) = self.cwd.parent().map(Path::to_path_buf) {
                    let left = self
                        .cwd
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(str::to_string);
                    self.cwd = parent;
                    self.reload_folders(left.as_deref());
                }
            }
            // 选定当前显示的文件夹。
            "space" => {
                self.dir = self.cwd.clone();
                self.mode = Mode::Dialog;
            }
            "/" | "e" => {
                self.input.set_value(&self.cwd.display().to_string());
                self.error = None;
                self.mode = Mode::Edit;
            }
            _ => {}
        }
        if self.cursor < self.offset {
            self.offset = self.cursor;
        } else if self.cursor >= self.offset + rows.max(1) {
            self.offset = self.cursor + 1 - rows.max(1);
        }
        Nav::None
    }

    fn edit_key(&mut self, key: &KeyEvent, name: &str) -> Nav {
        match name {
            "esc" => {
                self.mode = Mode::Dialog;
                self.error = None;
            }
            "ctrl+c" => return Nav::Pop,
            "enter" => {
                let path = expand_home(self.home.as_deref(), self.input.value().trim());
                if path.as_os_str().is_empty() {
                    self.error = Some("Enter a folder path".into());
                } else if !path.is_dir() {
                    // 无效值留在编辑器里并显示原因，而不是悄悄回退。
                    self.error = Some(format!("{} is not an existing folder", path.display()));
                } else {
                    self.dir = std::path::absolute(&path).unwrap_or(path);
                    self.error = None;
                    self.mode = Mode::Dialog;
                }
            }
            _ => {
                if self.input.handle_key(key) {
                    self.error = None;
                }
            }
        }
        Nav::None
    }

    fn browse_rows(height: u16) -> usize {
        (height as usize).saturating_sub(12).clamp(3, 12)
    }
}

impl Page for DirPicker {
    fn id(&self) -> ScreenId {
        self.id
    }

    fn overlay(&self) -> bool {
        true
    }

    fn on_key(&mut self, key: KeyEvent, cx: &Cx) -> Nav {
        let name = keys::name(&key);
        match self.mode {
            Mode::Dialog => self.dialog_key(&name, cx),
            Mode::Browse => self.browse_key(&name, Self::browse_rows(cx.height)),
            Mode::Edit => self.edit_key(&key, &name),
        }
    }

    fn on_paste(&mut self, pasted: &str, _cx: &Cx) -> Nav {
        if self.mode == Mode::Edit {
            self.input.insert_str(pasted);
            self.error = None;
        }
        Nav::None
    }

    fn on_task(&mut self, msg: TaskMsg, _cx: &Cx) -> Nav {
        if let TaskMsg::DirSaved(result) = msg {
            self.saving = false;
            return match result {
                Ok(path) => Nav::Many(vec![
                    Nav::Pop,
                    Nav::success(format!("Download directory set to {}", path.display())),
                ]),
                Err(e) => {
                    self.error = Some(describe(&e));
                    Nav::None
                }
            };
        }
        Nav::None
    }

    fn render(&self, f: &mut Frame, area: Rect, th: &Theme) {
        if area.width < 32 || area.height < 12 {
            widgets::lines(
                f,
                area,
                vec![Line::from(Span::styled(
                    text::truncate("Enlarge window; Esc cancels", area.width as usize),
                    fg(th.title),
                ))],
            );
            return;
        }
        let surface = Style::default().bg(th.surface.color()).fg(th.title.color());
        let muted = fg(th.muted).bg(th.surface.color());
        match self.mode {
            Mode::Dialog => {
                let dialog_w = 64.min(area.width - 2);
                let path_w = dialog_w.saturating_sub(4) as usize;
                let (title, primary) = match &self.target {
                    Target::Download { .. } => ("Download directory", "Download here"),
                    Target::Setting => ("Default download directory", "Save here"),
                };
                let mut lines = vec![Line::from(Span::styled(
                    title,
                    bold(th.title).bg(th.surface.color()),
                ))];
                if let Target::Download { title, .. } = &self.target {
                    lines.push(Line::from(Span::styled(
                        text::truncate(&text::clean(title), path_w),
                        muted,
                    )));
                }
                lines.push(Line::raw(""));
                for l in text::hard_wrap(&self.dir.display().to_string(), path_w) {
                    lines.push(Line::from(Span::styled(
                        l,
                        fg(th.accent).bg(th.surface.color()),
                    )));
                }
                lines.push(Line::raw(""));
                lines.push(widgets::button_row(
                    &[
                        (primary, self.focus == 0, false),
                        ("Choose another folder", self.focus == 1, false),
                    ],
                    surface,
                    th,
                ));
                if let Some(e) = &self.error {
                    lines.push(Line::raw(""));
                    for l in text::wrap(e, path_w) {
                        lines.push(Line::from(Span::styled(
                            l,
                            fg(th.error).bg(th.surface.color()),
                        )));
                    }
                }
                lines.push(Line::raw(""));
                let hint = if self.is_download() {
                    "e edit path · Esc use this folder · Ctrl+C cancel"
                } else {
                    "e edit path · Esc cancel"
                };
                lines.push(Line::from(Span::styled(
                    text::truncate(hint, path_w),
                    muted,
                )));
                let inner = widgets::dialog(f, area, dialog_w, lines.len() as u16 + 4, th);
                widgets::lines(
                    f,
                    Rect::new(
                        inner.x,
                        inner.y + 1,
                        inner.width,
                        inner.height.saturating_sub(1),
                    ),
                    lines,
                );
            }
            Mode::Browse => {
                let rows = Self::browse_rows(area.height);
                let dialog_w = 70.min(area.width - 2);
                let iw = dialog_w.saturating_sub(4) as usize;
                let mut lines = vec![
                    Line::from(Span::styled(
                        "Choose a folder",
                        bold(th.title).bg(th.surface.color()),
                    )),
                    Line::from(Span::styled(
                        text::truncate(&self.cwd.display().to_string(), iw),
                        fg(th.accent).bg(th.surface.color()),
                    )),
                    Line::raw(""),
                ];
                if let Some(e) = &self.error {
                    lines.push(Line::from(Span::styled(
                        text::truncate(e, iw),
                        fg(th.error).bg(th.surface.color()),
                    )));
                } else if self.folders.is_empty() {
                    lines.push(Line::from(Span::styled("  (no subfolders)", muted)));
                }
                for (i, name) in self.folders.iter().enumerate().skip(self.offset).take(rows) {
                    let mut row = list_row(&format!("{name}/"), i == self.cursor, iw, th);
                    // 对话框内保持 Surface 背景，只有选中行用选中样式。
                    if i != self.cursor {
                        row = Line::from(
                            row.spans
                                .into_iter()
                                .map(|s| Span::styled(s.content, s.style.bg(th.surface.color())))
                                .collect::<Vec<_>>(),
                        );
                    }
                    lines.push(row);
                }
                lines.push(Line::raw(""));
                lines.push(Line::from(Span::styled(
                    text::truncate(
                        "enter open · ← parent · space select this folder · / path · esc back",
                        iw,
                    ),
                    muted,
                )));
                let inner = widgets::dialog(
                    f,
                    area,
                    dialog_w,
                    (lines.len() as u16 + 4).min(area.height),
                    th,
                );
                widgets::lines(
                    f,
                    Rect::new(
                        inner.x,
                        inner.y + 1,
                        inner.width,
                        inner.height.saturating_sub(1),
                    ),
                    lines,
                );
            }
            Mode::Edit => {
                let dialog_w = 70.min(area.width - 2);
                let iw = dialog_w.saturating_sub(4) as usize;
                let mut lines = vec![
                    Line::from(Span::styled(
                        "Folder path",
                        bold(th.title).bg(th.surface.color()),
                    )),
                    Line::raw(""),
                    Line::from(self.input.spans(iw, true, th)),
                ];
                if let Some(e) = &self.error {
                    lines.push(Line::raw(""));
                    for l in text::wrap(e, iw) {
                        lines.push(Line::from(Span::styled(
                            l,
                            fg(th.error).bg(th.surface.color()),
                        )));
                    }
                }
                lines.push(Line::raw(""));
                lines.push(Line::from(Span::styled("enter accept · esc back", muted)));
                let inner = widgets::dialog(f, area, dialog_w, lines.len() as u16 + 4, th);
                widgets::lines(
                    f,
                    Rect::new(
                        inner.x,
                        inner.y + 1,
                        inner.width,
                        inner.height.saturating_sub(1),
                    ),
                    lines,
                );
            }
        }
    }
}

fn describe(err: &AppError) -> String {
    text::redact_urls(&text::clean(&err.to_string()))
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

    fn cx() -> Cx {
        let (tx, _rx) = unbounded_channel();
        Cx {
            tx,
            client: None,
            width: 90,
            height: 30,
            app: crate::test_support::app(),
        }
    }

    /// 临时目录树：root/{alpha/{inner}, Beta, .hidden, file.txt}
    fn tree() -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        for d in ["alpha/inner", "Beta", ".hidden"] {
            std::fs::create_dir_all(t.path().join(d)).unwrap();
        }
        std::fs::write(t.path().join("file.txt"), b"x").unwrap();
        t
    }

    #[test]
    fn folder_listing_hides_files_and_dot_dirs_and_sorts_case_insensitively() {
        let t = tree();
        assert_eq!(list_folders(t.path()).unwrap(), vec!["alpha", "Beta"]);
    }

    #[test]
    fn unreadable_directory_reports_an_error_instead_of_panicking() {
        assert!(list_folders(Path::new("/definitely/not/here")).is_err());
        let mut p = DirPicker::at(true, PathBuf::from("/definitely/not/here"));
        p.open_browser();
        assert!(
            p.error
                .as_deref()
                .is_some_and(|e| e.contains("Cannot read"))
        );
        draw(90, 30, |f| p.render(f, f.area(), &th()));
    }

    #[test]
    fn enter_descends_and_left_returns_to_the_folder_just_left() {
        let t = tree();
        let mut p = DirPicker::at(true, t.path().to_path_buf());
        p.open_browser();
        assert_eq!(p.folders, vec!["alpha", "Beta"]);
        p.on_key(key(KeyCode::Enter), &cx()); // 进入 alpha
        assert_eq!(p.cwd, t.path().join("alpha"));
        assert_eq!(p.folders, vec!["inner"]);
        p.on_key(key(KeyCode::Left), &cx()); // 回到上级
        assert_eq!(p.cwd, t.path());
        assert_eq!(p.folders[p.cursor], "alpha", "光标应停在刚离开的文件夹上");
    }

    #[test]
    fn space_selects_the_current_folder_and_returns_to_the_dialog() {
        let t = tree();
        let mut p = DirPicker::at(true, t.path().to_path_buf());
        p.open_browser();
        p.on_key(key(KeyCode::Down), &cx());
        p.on_key(key(KeyCode::Enter), &cx()); // 进入 Beta
        p.on_key(key(KeyCode::Char(' ')), &cx());
        assert_eq!(p.dir, t.path().join("Beta"));
        assert_eq!(p.mode, Mode::Dialog);
    }

    #[test]
    fn esc_in_the_browser_returns_to_the_dialog_without_changing_the_folder() {
        let t = tree();
        let mut p = DirPicker::at(true, t.path().to_path_buf());
        p.open_browser();
        p.on_key(key(KeyCode::Enter), &cx());
        p.on_key(key(KeyCode::Esc), &cx());
        assert_eq!(p.mode, Mode::Dialog);
        assert_eq!(p.dir, t.path(), "没有按 Space 就不改目录");
    }

    #[test]
    fn typed_path_must_be_an_existing_folder() {
        let t = tree();
        let mut p = DirPicker::at(true, t.path().to_path_buf());
        p.on_key(key(KeyCode::Char('e')), &cx());
        assert_eq!(p.mode, Mode::Edit);
        p.input
            .set_value(&t.path().join("missing").display().to_string());
        p.on_key(key(KeyCode::Enter), &cx());
        assert_eq!(p.mode, Mode::Edit, "无效路径留在编辑器里");
        assert!(
            p.error
                .as_deref()
                .is_some_and(|e| e.contains("not an existing folder"))
        );
        // 文件也不是文件夹。
        p.input
            .set_value(&t.path().join("file.txt").display().to_string());
        p.on_key(key(KeyCode::Enter), &cx());
        assert_eq!(p.mode, Mode::Edit);
        // 有效路径被接受。
        p.input
            .set_value(&t.path().join("alpha").display().to_string());
        p.on_key(key(KeyCode::Enter), &cx());
        assert_eq!(p.mode, Mode::Dialog);
        assert_eq!(p.dir, t.path().join("alpha"));
    }

    #[test]
    fn editing_the_path_clears_the_error() {
        let mut p = DirPicker::at(true, PathBuf::from("/"));
        p.on_key(key(KeyCode::Char('/')), &cx());
        p.input.set_value("");
        p.on_key(key(KeyCode::Enter), &cx());
        assert!(p.error.is_some());
        p.on_key(key(KeyCode::Char('x')), &cx());
        assert!(p.error.is_none());
    }

    #[tokio::test]
    async fn download_here_starts_the_download_in_the_displayed_folder() {
        let t = tree();
        let mut p = DirPicker::at(true, t.path().to_path_buf());
        assert!(matches!(
            p.on_key(key(KeyCode::Enter), &cx()),
            Nav::Replace(_)
        ));
    }

    #[tokio::test]
    async fn esc_in_the_download_dialog_uses_the_displayed_folder_but_ctrl_c_cancels() {
        let t = tree();
        let mut p = DirPicker::at(true, t.path().to_path_buf());
        assert!(matches!(
            p.on_key(key(KeyCode::Esc), &cx()),
            Nav::Replace(_)
        ));
        let mut p = DirPicker::at(true, t.path().to_path_buf());
        assert!(matches!(p.on_key(ctrl('c'), &cx()), Nav::Pop));
    }

    #[test]
    fn esc_in_the_settings_dialog_cancels_without_saving() {
        let mut p = DirPicker::at(false, PathBuf::from("/"));
        assert!(matches!(p.on_key(key(KeyCode::Esc), &cx()), Nav::Pop));
        assert!(!p.saving);
    }

    #[test]
    fn choosing_another_folder_opens_the_browser() {
        let t = tree();
        let mut p = DirPicker::at(true, t.path().to_path_buf());
        p.on_key(key(KeyCode::Tab), &cx());
        p.on_key(key(KeyCode::Enter), &cx());
        assert_eq!(p.mode, Mode::Browse);
    }

    #[test]
    fn save_failure_keeps_the_dialog_open_with_the_reason() {
        let mut p = DirPicker::at(false, PathBuf::from("/"));
        p.saving = true;
        let err = Arc::new(AppError::Client(zlib_eapi::ClientError::EapiRejected(
            "disk says no".into(),
        )));
        let nav = p.on_task(TaskMsg::DirSaved(Err(err)), &cx());
        assert!(matches!(nav, Nav::None));
        assert!(
            !p.saving
                && p.error
                    .as_deref()
                    .is_some_and(|e| e.contains("disk says no"))
        );
    }

    #[test]
    fn save_success_closes_and_reports_the_path() {
        let mut p = DirPicker::at(false, PathBuf::from("/"));
        match p.on_task(TaskMsg::DirSaved(Ok(PathBuf::from("/data/books"))), &cx()) {
            Nav::Many(v) => {
                assert!(matches!(&v[1], Nav::Notice(_, m) if m.contains("/data/books")))
            }
            _ => panic!("expected pop + notice"),
        }
    }

    #[test]
    fn dialog_shows_the_folder_book_and_both_buttons() {
        let t = tree();
        let p = DirPicker::at(true, t.path().to_path_buf());
        let screen = screen_text(&draw(90, 30, |f| p.render(f, f.area(), &th())));
        for want in [
            "Download directory",
            "Dune",
            "Download here",
            "Choose another folder",
            "Esc use this folder",
        ] {
            assert!(screen.contains(want), "missing {want:?}\n{screen}");
        }
        let s = DirPicker::at(false, t.path().to_path_buf());
        let screen = screen_text(&draw(90, 30, |f| s.render(f, f.area(), &th())));
        assert!(screen.contains("Save here") && screen.contains("Esc cancel"));
    }

    #[test]
    fn home_expansion_handles_tilde_forms() {
        // 家目录是显式传入的：测试不再需要 `unsafe { set_var("HOME", ..) }` 去改进程环境
        //（那会影响同一进程里并行跑的其它测试）。
        let home = Some(Path::new("/home/test"));
        assert_eq!(expand_home(home, "~"), PathBuf::from("/home/test"));
        assert_eq!(
            expand_home(home, "~/Books"),
            PathBuf::from("/home/test/Books")
        );
        assert_eq!(expand_home(home, "/abs"), PathBuf::from("/abs"));
        assert_eq!(expand_home(home, "~other"), PathBuf::from("~other"));
    }

    #[test]
    fn without_a_home_directory_a_tilde_is_left_alone_instead_of_guessed() {
        assert_eq!(expand_home(None, "~"), PathBuf::from("~"));
        assert_eq!(expand_home(None, "~/Books"), PathBuf::from("~/Books"));
        assert_eq!(expand_home(None, "/abs"), PathBuf::from("/abs"));
    }

    #[test]
    fn rendering_never_panics_on_small_terminals_in_any_mode() {
        let t = tree();
        for (w, h) in [(1u16, 1u16), (31, 11), (40, 14), (200, 5)] {
            let mut p = DirPicker::at(true, t.path().to_path_buf());
            draw(w, h, |f| p.render(f, f.area(), &th()));
            p.open_browser();
            draw(w, h, |f| p.render(f, f.area(), &th()));
            p.mode = Mode::Edit;
            draw(w, h, |f| p.render(f, f.area(), &th()));
        }
    }

    #[test]
    fn the_picker_starts_in_the_saved_directory_and_takes_its_home_from_the_context() {
        let root = tempfile::tempdir().unwrap();
        let app = AppContext::for_tests(root.path());
        let saved = app.settings().set_download_dir(root.path()).unwrap();

        let p = DirPicker::for_setting(&app);

        assert_eq!(p.dir, saved);
        assert_eq!(p.home.as_deref(), Some(root.path().join("home").as_path()));
    }
}
