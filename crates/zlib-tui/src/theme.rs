//! 主题：对应 Go 版本的 `theme.go` / `codex_themes.go` / `theme_contrast.go`。
//!
//! 与 Go 版本的一个结构差异：Go 用包级变量 `currentTheme`，Rust 里主题是显式传递的
//! 值（`&Theme`），渲染函数是纯函数，测试时无需操心全局状态被别的测试改写。
//!
//! 内置调色板来自语法高亮配色，再按 WCAG AA（4.5:1）把每个文字角色拉到
//! 与背景可读的对比度——否则语法配色里刻意压暗的“注释色”会让次要文字几乎看不见。

use ratatui::style::Color;

pub const DEFAULT_THEME: &str = "catppuccin-mocha";

/// 选择器里的顺序：先深色后浅色。
pub const THEME_ORDER: &[&str] = &[
    "catppuccin-mocha",
    "gruvbox-dark",
    "dracula",
    "tokyo",
    "nord",
    "solarized-dark",
    "monokai-extended",
    "one-half-dark",
    "two-dark",
    "catppuccin-macchiato",
    "base16-ocean-dark",
    "sublime-snazzy",
    "github",
    "catppuccin-latte",
    "gruvbox-light",
    "solarized-light",
    "one-half-light",
    "monokai-extended-light",
    "base16-ocean-light",
    "coldark-cold",
];

/// 低于这个 RGB 距离，两点渐变看起来就是单色。
const WORDMARK_MIN_RAMP_SPAN: f64 = 48.0;
/// WCAG 2.x AA 对普通文字的对比度要求。
pub const MIN_TEXT_CONTRAST: f64 = 4.5;
/// 两个角色（例如两种文件格式）要被看成不同颜色所需的最小 RGB 距离。
const MIN_ROLE_DISTANCE: f64 = 60.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    /// 解析 `#rrggbb`；格式错误时返回黑色（内置调色板都是常量，不会触发）。
    pub fn hex(s: &str) -> Rgb {
        let s = s.trim_start_matches('#');
        let p = |i: usize| u8::from_str_radix(s.get(i..i + 2).unwrap_or("00"), 16).unwrap_or(0);
        Rgb(p(0), p(2), p(4))
    }

    pub fn color(self) -> Color {
        Color::Rgb(self.0, self.1, self.2)
    }

    pub fn distance(self, other: Rgb) -> f64 {
        let d = |a: u8, b: u8| f64::from(a) - f64::from(b);
        (d(self.0, other.0).powi(2) + d(self.1, other.1).powi(2) + d(self.2, other.2).powi(2))
            .sqrt()
    }

    /// WCAG 2.x 相对亮度。
    pub fn luminance(self) -> f64 {
        let lin = |v: u8| {
            let s = f64::from(v) / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(self.0) + 0.7152 * lin(self.1) + 0.0722 * lin(self.2)
    }

    /// 向 `other` 混合 t（0..=1）。
    pub fn mix(self, other: Rgb, t: f64) -> Rgb {
        let m = |a: u8, b: u8| (f64::from(a) + (f64::from(b) - f64::from(a)) * t).round() as u8;
        Rgb(m(self.0, other.0), m(self.1, other.1), m(self.2, other.2))
    }
}

/// WCAG 2.x 对比度（1..=21）。
pub fn contrast_ratio(a: Rgb, b: Rgb) -> f64 {
    let (la, lb) = (a.luminance(), b.luminance());
    let (hi, lo) = if la < lb { (lb, la) } else { (la, lb) };
    (hi + 0.05) / (lo + 0.05)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Theme {
    pub background: Rgb,
    /// 边框、标题、选中项、spinner。
    pub accent: Rgb,
    /// ID 列等可点击元素。
    pub link: Rgb,
    /// 书名等主要内容。
    pub title: Rgb,
    pub success: Rgb,
    pub error: Rgb,
    /// 剩余额度 ≤ 3 等。
    pub warning: Rgb,
    pub info: Rgb,
    /// 次要文字、标签。
    pub muted: Rgb,
    /// 进度条空槽、选中行背景。
    pub surface: Rgb,
    pub ext_epub: Rgb,
    pub ext_pdf: Rgb,
    pub ext_mobi: Rgb,
    pub ext_fb2: Rgb,
}

impl Theme {
    /// 文件格式对应的颜色。
    pub fn ext_color(&self, ext: &str) -> Rgb {
        match ext.trim().to_ascii_uppercase().as_str() {
            "EPUB" => self.ext_epub,
            "PDF" => self.ext_pdf,
            "MOBI" | "AZW" | "AZW3" => self.ext_mobi,
            "FB2" | "DJVU" | "DJV" => self.ext_fb2,
            _ => self.info,
        }
    }

    /// 剩余下载额度的颜色：≤0 红，≤3 黄，否则绿。
    pub fn remaining_color(&self, remaining: i64) -> Rgb {
        match remaining {
            r if r <= 0 => self.error,
            r if r <= 3 => self.warning,
            _ => self.success,
        }
    }

    /// 首页字标渐变的终点色：优先 Link，其次 Info、Success——
    /// 让 Link 与 Accent 几乎相同的主题仍然能看出渐变。
    pub fn wordmark_ramp_end(&self) -> Rgb {
        let mut best = (self.link, -1.0_f64);
        for candidate in [self.link, self.info, self.success] {
            let span = self.accent.distance(candidate);
            if span >= WORDMARK_MIN_RAMP_SPAN {
                return candidate;
            }
            if span > best.1 {
                best = (candidate, span);
            }
        }
        best.0
    }
}

/// 把 `fg` 朝黑/白（取与背景相反者）一步步移动，直到与 `bg` 的对比度达到 `ratio`。
pub fn readable_on(fg: Rgb, bg: Rgb, ratio: f64) -> Rgb {
    if contrast_ratio(fg, bg) >= ratio {
        return fg;
    }
    let target = if bg.luminance() > 0.5 {
        Rgb(0, 0, 0)
    } else {
        Rgb(255, 255, 255)
    };
    for step in 1..=20 {
        let mixed = fg.mix(target, f64::from(step) / 20.0);
        if contrast_ratio(mixed, bg) >= ratio {
            return mixed;
        }
    }
    target
}

fn nearest_distance(c: Rgb, others: &[Rgb]) -> f64 {
    others
        .iter()
        .map(|o| c.distance(*o))
        .fold(f64::INFINITY, f64::min)
}

/// 从候选里按顺序挑 n 个，跳过与已选颜色太近者；不足 n 个时用“离已选最远”的剩余候选补齐。
fn distinct_colors(n: usize, candidates: &[Rgb]) -> Vec<Rgb> {
    let mut picked: Vec<Rgb> = Vec::with_capacity(n);
    let mut rest: Vec<Rgb> = Vec::new();
    for &c in candidates {
        if picked.len() < n && nearest_distance(c, &picked) >= MIN_ROLE_DISTANCE {
            picked.push(c);
        } else {
            rest.push(c);
        }
    }
    while picked.len() < n && !rest.is_empty() {
        let mut best = 0;
        for (i, c) in rest.iter().enumerate() {
            if nearest_distance(*c, &picked) > nearest_distance(rest[best], &picked) {
                best = i;
            }
        }
        picked.push(rest.remove(best));
    }
    picked
}

/// 第一个与 `others` 都相距足够远的候选；都不满足时取最远的。
fn distinct_from(candidates: &[Rgb], others: &[Rgb]) -> Rgb {
    let mut best = candidates[0];
    for &c in candidates {
        if nearest_distance(c, others) >= MIN_ROLE_DISTANCE {
            return c;
        }
        if nearest_distance(c, others) > nearest_distance(best, others) {
            best = c;
        }
    }
    best
}

/// 把所有文字角色拉到与背景至少 4.5:1。选中行在 Surface 上画 Title，所以 Title 对 Surface 也要达标。
fn readable_theme(mut t: Theme) -> Theme {
    let bg = t.background;
    for role in [
        &mut t.accent,
        &mut t.link,
        &mut t.title,
        &mut t.success,
        &mut t.error,
        &mut t.warning,
        &mut t.info,
        &mut t.muted,
        &mut t.ext_epub,
        &mut t.ext_pdf,
        &mut t.ext_mobi,
        &mut t.ext_fb2,
    ] {
        *role = readable_on(*role, bg, MIN_TEXT_CONTRAST);
    }
    t.title = readable_on(t.title, t.surface, MIN_TEXT_CONTRAST);
    t
}

/// 语法调色板 → 界面角色。参数顺序与 Go 的 `codexPalette` 一致。
fn codex_palette(
    fg: &str,
    keyword: &str,
    function: &str,
    string: &str,
    comment: &str,
    number: &str,
    bg: &str,
) -> Theme {
    let background = Rgb::hex(bg);
    let (mut success, mut error) = (Rgb::hex("#a6e3a1"), Rgb::hex("#f38ba8"));
    let mut warnings = ["#f9e2af", "#fab387"];
    // 状态色固定而不取自调色板：某调色板的 “number” 色曾让 github 主题的 Warning 变成蓝色。
    let surface = if i32::from(background.0) * 299
        + i32::from(background.1) * 587
        + i32::from(background.2) * 114
        > 160_000
    {
        success = Rgb::hex("#247a36");
        error = Rgb::hex("#c43440");
        warnings = ["#8a5a00", "#b03500"];
        Rgb(
            background.0 - background.0 / 10,
            background.1 - background.1 / 10,
            background.2 - background.2 / 10,
        )
    } else {
        let up = |v: u8| v + (255 - v) / 8;
        Rgb(up(background.0), up(background.1), up(background.2))
    };
    let function_color = Rgb::hex(function);
    let placeholder = Rgb::hex(fg);
    // 第一遍：只处理已定义的角色（Warning / 文件格式色稍后再选）。
    let mut base = Theme {
        background,
        accent: Rgb::hex(keyword),
        link: function_color,
        title: placeholder,
        success,
        error,
        warning: placeholder,
        info: function_color,
        muted: Rgb::hex(comment),
        surface,
        ext_epub: placeholder,
        ext_pdf: placeholder,
        ext_mobi: placeholder,
        ext_fb2: placeholder,
    };
    for role in [
        &mut base.accent,
        &mut base.link,
        &mut base.title,
        &mut base.success,
        &mut base.error,
        &mut base.info,
        &mut base.muted,
    ] {
        *role = readable_on(*role, background, MIN_TEXT_CONTRAST);
    }
    base.title = readable_on(base.title, base.surface, MIN_TEXT_CONTRAST);

    // 必须在上面的“拉到可读”之后再挑互相有区别的颜色：浅色背景上的粉彩语法色会收敛到接近黑色。
    let readable = |hexes: &[&str]| -> Vec<Rgb> {
        hexes
            .iter()
            .map(|h| readable_on(Rgb::hex(h), background, MIN_TEXT_CONTRAST))
            .collect()
    };
    // Warning 不能看起来像链接或错误：先琥珀，再橙。
    base.warning = distinct_from(&readable(&warnings), &[base.info, base.link, base.error]);
    // 有的调色板给两种 token 用同一个颜色（gruvbox 的字符串和函数），不够用时回退到状态色。
    let mut candidates = readable(&[string, function, number, keyword]);
    candidates.extend([base.warning, base.success, base.error, base.title]);
    let ext = distinct_colors(4, &candidates);
    base.ext_epub = ext[0];
    base.ext_pdf = ext[1];
    base.ext_mobi = ext[2];
    base.ext_fb2 = ext[3];
    readable_theme(base)
}

fn tokyo() -> Theme {
    Theme {
        background: Rgb::hex("#1a1b26"),
        accent: Rgb::hex("#7aa2f7"),
        link: Rgb::hex("#7dcfff"),
        title: Rgb::hex("#a9b1d6"),
        success: Rgb::hex("#9ece6a"),
        error: Rgb::hex("#f7768e"),
        warning: Rgb::hex("#e0af68"),
        info: Rgb::hex("#73daca"),
        muted: Rgb::hex("#565f89"),
        surface: Rgb::hex("#24283b"),
        ext_epub: Rgb::hex("#9ece6a"),
        ext_pdf: Rgb::hex("#7dcfff"),
        ext_mobi: Rgb::hex("#e0af68"),
        ext_fb2: Rgb::hex("#bb9af7"),
    }
}

/// 按名字取内置主题（名字需为规范名，别名先过 `recognized_theme`）。
pub fn named_theme(name: &str) -> Option<Theme> {
    let t = match name {
        "tokyo" => tokyo(),
        "base16-ocean-dark" => codex_palette(
            "#c0c5ce", "#b48ead", "#8fa1b3", "#a3be8c", "#65737e", "#d08770", "#2b303b",
        ),
        "base16-ocean-light" => codex_palette(
            "#4f5b66", "#b48ead", "#d08770", "#a3be8c", "#a7adba", "#d08770", "#eff1f5",
        ),
        "catppuccin-latte" => codex_palette(
            "#4c4f69", "#8839ef", "#1e66f5", "#40a02b", "#7c7f93", "#fe640b", "#eff1f5",
        ),
        "catppuccin-macchiato" => codex_palette(
            "#cad3f5", "#c6a0f6", "#8aadf4", "#a6da95", "#939ab7", "#f5a97f", "#24273a",
        ),
        "catppuccin-mocha" => codex_palette(
            "#cdd6f4", "#cba6f7", "#89b4fa", "#a6e3a1", "#9399b2", "#fab387", "#1e1e2e",
        ),
        "coldark-cold" => codex_palette(
            "#111b27", "#a04900", "#7c00aa", "#116b00", "#3c526d", "#755f00", "#e3eaf2",
        ),
        "dracula" => codex_palette(
            "#f8f8f2", "#8be9fd", "#50fa7b", "#f1fa8c", "#6272a4", "#bd93f9", "#282a36",
        ),
        "github" => codex_palette(
            "#333333", "#a71d5d", "#795da3", "#183691", "#969896", "#0086b3", "#ffffff",
        ),
        "gruvbox-dark" => codex_palette(
            "#fbf1c7", "#8ec07c", "#b8bb26", "#b8bb26", "#928374", "#d3869b", "#282828",
        ),
        "gruvbox-light" => codex_palette(
            "#282828", "#427b58", "#79740e", "#79740e", "#928374", "#8f3f71", "#fbf1c7",
        ),
        "monokai-extended" => codex_palette(
            "#f8f8f2", "#66d9ef", "#a6e22e", "#e6db74", "#75715e", "#be84ff", "#222222",
        ),
        "monokai-extended-light" => codex_palette(
            "#49483e", "#0089b3", "#679c00", "#998f2f", "#75715e", "#684d99", "#fafafa",
        ),
        "nord" => codex_palette(
            "#d8dee9", "#81a1c1", "#88c0d0", "#a3be8c", "#616e88", "#b48ead", "#2e3440",
        ),
        "one-half-dark" => codex_palette(
            "#dcdfe4", "#c678dd", "#61afef", "#98c379", "#5c6370", "#e5c07b", "#282c34",
        ),
        "one-half-light" => codex_palette(
            "#383a42", "#a626a4", "#0184bc", "#50a14f", "#a0a1a7", "#c18401", "#fafafa",
        ),
        "solarized-dark" => codex_palette(
            "#839496", "#268bd2", "#b58900", "#2aa198", "#586e75", "#6c71c4", "#002b36",
        ),
        "solarized-light" => codex_palette(
            "#657b83", "#268bd2", "#b58900", "#2aa198", "#93a1a1", "#6c71c4", "#fdf6e3",
        ),
        "sublime-snazzy" => codex_palette(
            "#f8f8f2", "#9aedfe", "#9aedfe", "#f3f99d", "#686868", "#f1f1f0", "#282a36",
        ),
        "two-dark" => codex_palette(
            "#abb2bf", "#c678dd", "#61afef", "#98c379", "#5c6370", "#d19a66", "#282c34",
        ),
        _ => return None,
    };
    Some(readable_theme(t))
}

/// 规范化已保存/环境变量里的主题名：旧版别名先映射，未知名字返回 `None`。
pub fn recognized_theme(name: &str) -> Option<&'static str> {
    let canonical = match name.trim() {
        "mocha" => "catppuccin-mocha",
        "latte" => "catppuccin-latte",
        "gruvbox" => "gruvbox-dark",
        other => other,
    };
    THEME_ORDER.iter().copied().find(|n| *n == canonical)
}

/// 解析生效主题名；无效/未设置时回退默认主题。
pub fn resolve(name: Option<&str>) -> (&'static str, Theme) {
    let canonical = name.and_then(recognized_theme).unwrap_or(DEFAULT_THEME);
    (
        canonical,
        named_theme(canonical).expect("every name in THEME_ORDER has a palette"),
    )
}

/// 字标渐变：在 `a` 与 `b` 之间线性插值出 `n` 个颜色。
pub fn blend_1d(n: usize, a: Rgb, b: Rgb) -> Vec<Rgb> {
    if n <= 1 {
        return vec![a; n];
    }
    (0..n)
        .map(|i| a.mix(b, i as f64 / (n - 1) as f64))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_listed_theme_resolves_to_a_palette() {
        for name in THEME_ORDER {
            assert!(named_theme(name).is_some(), "{name} has no palette");
        }
        assert_eq!(THEME_ORDER.len(), 20);
    }

    #[test]
    fn every_text_role_is_readable_on_its_background() {
        for name in THEME_ORDER {
            let t = named_theme(name).unwrap();
            for (role, color) in [
                ("accent", t.accent),
                ("link", t.link),
                ("title", t.title),
                ("success", t.success),
                ("error", t.error),
                ("warning", t.warning),
                ("info", t.info),
                ("muted", t.muted),
                ("ext_epub", t.ext_epub),
                ("ext_pdf", t.ext_pdf),
                ("ext_mobi", t.ext_mobi),
                ("ext_fb2", t.ext_fb2),
            ] {
                let ratio = contrast_ratio(color, t.background);
                assert!(
                    ratio >= MIN_TEXT_CONTRAST - 0.05,
                    "{name}.{role} contrast {ratio:.2} < {MIN_TEXT_CONTRAST}"
                );
            }
            // 选中行在 Surface 上画 Title。
            assert!(
                contrast_ratio(t.title, t.surface) >= MIN_TEXT_CONTRAST - 0.05,
                "{name}: title on surface"
            );
        }
    }

    #[test]
    fn readable_on_moves_toward_the_opposite_extreme() {
        let dark_bg = Rgb(0x1e, 0x1e, 0x2e);
        let dim = Rgb(0x40, 0x40, 0x50);
        let fixed = readable_on(dim, dark_bg, 4.5);
        assert!(contrast_ratio(fixed, dark_bg) >= 4.5);
        assert!(fixed.0 > dim.0, "在深色背景上应该变亮");

        let light_bg = Rgb(0xff, 0xff, 0xff);
        let pale = Rgb(0xcc, 0xcc, 0xcc);
        let fixed = readable_on(pale, light_bg, 4.5);
        assert!(fixed.0 < pale.0, "在浅色背景上应该变暗");
        // 已经达标时原样返回。
        assert_eq!(readable_on(Rgb(0, 0, 0), light_bg, 4.5), Rgb(0, 0, 0));
    }

    #[test]
    fn contrast_of_black_on_white_is_21() {
        assert!((contrast_ratio(Rgb(0, 0, 0), Rgb(255, 255, 255)) - 21.0).abs() < 0.01);
    }

    #[test]
    fn legacy_aliases_map_to_canonical_names() {
        assert_eq!(recognized_theme("mocha"), Some("catppuccin-mocha"));
        assert_eq!(recognized_theme("latte"), Some("catppuccin-latte"));
        assert_eq!(recognized_theme("gruvbox"), Some("gruvbox-dark"));
        assert_eq!(recognized_theme("nord"), Some("nord"));
        assert_eq!(recognized_theme("no-such-theme"), None);
    }

    #[test]
    fn resolve_falls_back_to_default_for_unknown_names() {
        assert_eq!(resolve(None).0, DEFAULT_THEME);
        assert_eq!(resolve(Some("bogus")).0, DEFAULT_THEME);
        assert_eq!(resolve(Some("dracula")).0, "dracula");
    }

    #[test]
    fn wordmark_ramp_end_avoids_a_flat_gradient() {
        let mut t = named_theme("catppuccin-mocha").unwrap();
        t.link = t.accent; // Link 与 Accent 相同：渐变会是单色
        t.info = Rgb(0, 255, 0);
        let end = t.wordmark_ramp_end();
        assert!(
            t.accent.distance(end) >= WORDMARK_MIN_RAMP_SPAN,
            "应改用 Info 作为终点"
        );
    }

    #[test]
    fn blend_1d_hits_both_endpoints() {
        let ramp = blend_1d(5, Rgb(0, 0, 0), Rgb(200, 100, 50));
        assert_eq!(ramp.len(), 5);
        assert_eq!(ramp[0], Rgb(0, 0, 0));
        assert_eq!(ramp[4], Rgb(200, 100, 50));
        assert_eq!(blend_1d(1, Rgb(1, 2, 3), Rgb(9, 9, 9)), vec![Rgb(1, 2, 3)]);
        assert!(blend_1d(0, Rgb(1, 2, 3), Rgb(9, 9, 9)).is_empty());
    }

    #[test]
    fn remaining_quota_color_thresholds() {
        let t = named_theme(DEFAULT_THEME).unwrap();
        assert_eq!(t.remaining_color(0), t.error);
        assert_eq!(t.remaining_color(-1), t.error);
        assert_eq!(t.remaining_color(3), t.warning);
        assert_eq!(t.remaining_color(4), t.success);
    }

    #[test]
    fn extension_colors_group_related_formats() {
        let t = named_theme(DEFAULT_THEME).unwrap();
        assert_eq!(t.ext_color("epub"), t.ext_epub);
        assert_eq!(t.ext_color(" AZW3 "), t.ext_mobi);
        assert_eq!(t.ext_color("djvu"), t.ext_fb2);
        assert_eq!(t.ext_color("txt"), t.info);
    }
}
