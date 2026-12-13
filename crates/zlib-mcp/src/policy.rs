//! 服务器策略：哪些工具对 agent 开放，文件系统访问被限制在哪里。
//!
//! 对应 Go 版本 `mcp_paths.go`（`resolveAllowedDir` / `confineToDir`）和
//! `mcpServerOptions` 里的各个开关。
//!
//! 为什么单独成模块：这里的每一条规则都是安全边界，而 MCP 的调用方是
//! LLM agent——它可能被书名、简介里的提示注入诱导去写任意路径。所以这些
//! 函数都写成**不碰网络、不碰全局状态的纯函数**，可以脱离服务器单独测试，
//! 每一种逃逸方式（`..`、符号链接、根目录之外）都有对应的单元测试。

use std::path::{Component, Path, PathBuf};

/// 启动时确定、整个进程生命周期内不变的策略。
#[derive(Debug, Clone, Default)]
pub struct Policy {
    /// 只暴露只读工具：下载、删除历史、WeRead 导入全部关闭。
    pub read_only: bool,
    pub disable_download: bool,
    pub disable_history_delete: bool,
    pub disable_weread: bool,
    /// `--allowed-dir` 解析出的**真实路径**（已解开符号链接）；`None` 表示不限制。
    pub allowed_dir: Option<PathBuf>,
}

impl Policy {
    pub fn download_enabled(&self) -> bool {
        !self.read_only && !self.disable_download
    }

    pub fn history_delete_enabled(&self) -> bool {
        !self.read_only && !self.disable_history_delete
    }

    pub fn weread_enabled(&self) -> bool {
        !self.read_only && !self.disable_weread
    }
}

/// 展开开头的 `~`。只认 `~` 本身和 `~/…`（`~user` 不展开，原样返回），
/// 与 Go 版本 `expandTilde` 一致。
///
/// 家目录由调用方显式给出（来自应用上下文），这个函数不再自己去问系统——
/// 这样它才真的是模块文档里说的"不碰全局状态的纯函数"，测试也不需要开发机上有家目录。
pub fn expand_tilde(home: Option<&Path>, raw: &str) -> Result<PathBuf, String> {
    let Some(rest) = raw.strip_prefix('~') else {
        return Ok(PathBuf::from(raw));
    };
    // `~user/…` 之类：不是当前用户的主目录，保持原样，不要猜。
    if !(rest.is_empty() || rest.starts_with('/') || rest.starts_with(std::path::MAIN_SEPARATOR)) {
        return Ok(PathBuf::from(raw));
    }
    let home = home.ok_or_else(|| format!("cannot expand {raw:?}: no home directory"))?;
    Ok(home.join(rest.trim_start_matches(['/', std::path::MAIN_SEPARATOR])))
}

/// 校验 `--allowed-dir`，返回它的真实路径。空字符串表示不限制。
///
/// 返回真实路径（`canonicalize`）而不是用户写的字符串：后面
/// [`confine_to_dir`] 比较的是"解开符号链接之后"的路径，根目录本身也必须
/// 是同一种形式，否则 `/tmp`（macOS 上是 `/private/tmp` 的链接）这类
/// 根目录会让所有合法路径都被误判为"在目录之外"。
pub fn resolve_allowed_dir(home: Option<&Path>, raw: &str) -> Result<Option<PathBuf>, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let expanded = expand_tilde(home, raw)?;
    let real =
        std::fs::canonicalize(&expanded).map_err(|e| format!("allowed directory {raw:?}: {e}"))?;
    if !real.is_dir() {
        return Err(format!("allowed directory {raw:?} is not a directory"));
    }
    Ok(Some(real))
}

/// 纯词法的路径规整：丢掉 `.`，让 `..` 吃掉前一级。等价于 Go 的
/// `filepath.Clean`。`std::path::absolute` **不会**处理 `..`，所以
/// `root/../outside` 如果不先规整，后面的前缀比较会被骗过去。
fn lexical_clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                // 已经在根上时 `..` 还是根（`/..` == `/`），不能往外再退。
                if !matches!(
                    out.components().next_back(),
                    Some(Component::RootDir | Component::Prefix(_)) | None
                ) {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// 把 `target` 解开符号链接后，必须落在 `root`（来自 [`resolve_allowed_dir`]
/// 的真实路径）之内，否则报错；成功时返回解开符号链接后的路径。
///
/// 检查的是**解析后的路径**，不是调用方给的字符串：`root` 里面的一个符号链接
/// 指向 `root` 之外时，字符串前缀检查会放行，这里不会。
///
/// 目标还不存在（比如即将创建的下载目录）时，只能解析它已存在的那一段祖先；
/// 不存在的部分不可能是符号链接，直接接在后面。
pub fn confine_to_dir(root: &Path, target: &Path) -> Result<PathBuf, String> {
    let abs = std::path::absolute(target).map_err(|e| format!("{}: {e}", target.display()))?;
    let abs = lexical_clean(&abs);

    // 从目标往上找第一个真实存在的祖先，沿途记下还不存在的部分。
    let mut existing = abs.clone();
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    loop {
        match std::fs::symlink_metadata(&existing) {
            Ok(_) => break,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let name = existing
                    .file_name()
                    .ok_or_else(|| format!("{}: no existing parent directory", target.display()))?
                    .to_os_string();
                missing.push(name);
                if !existing.pop() {
                    return Err(format!(
                        "{}: no existing parent directory",
                        target.display()
                    ));
                }
            }
            Err(e) => return Err(format!("{}: {e}", target.display())),
        }
    }

    // 解析失败一律拒绝（fail closed）：宁可误拒，也不能因为解析不了就放行。
    let real = std::fs::canonicalize(&existing).map_err(|e| {
        format!(
            "{}: cannot resolve the path for the allowed directory check: {e}",
            target.display()
        )
    })?;
    let mut resolved = real;
    for name in missing.iter().rev() {
        resolved.push(name);
    }

    if resolved.strip_prefix(root).is_err() {
        return Err(format!(
            "{} is outside the allowed directory {}",
            target.display(),
            root.display()
        ));
    }
    Ok(resolved)
}

/// 选出下载目录，优先级：调用方给的 `dir` > 用户配置的默认下载目录 >
/// `allowed_dir` > 当前目录。设置了 `allowed_dir` 时，结果必须在它里面。
///
/// `configured` 是用户通过 `ZLIB_DOWNLOAD_DIR` 或 `zlib config download-dir`
/// 设置的默认目录。它在 `allowed_dir` 之外时**跳过而不是报错**：agent 改不了
/// 环境变量，如果这里报错，所有没带 `dir` 的下载都会永远失败。
///
/// 只做解析和检查，**不创建目录**——目录由下载本身在确认书存在之后创建，
/// 这样一个写错的书 ID 不会留下一个空目录。
pub fn resolve_download_dir(
    home: Option<&Path>,
    requested: Option<&str>,
    configured: Option<&Path>,
    allowed_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    let requested = requested.map(str::trim).filter(|d| !d.is_empty());

    let dir = match requested {
        Some(raw) => expand_tilde(home, raw)?,
        None => {
            let fallback = allowed_dir
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            match (configured, allowed_dir) {
                (Some(cfg), None) => cfg.to_path_buf(),
                (Some(cfg), Some(root)) if confine_to_dir(root, cfg).is_ok() => cfg.to_path_buf(),
                _ => fallback,
            }
        }
    };

    match allowed_dir {
        Some(root) => confine_to_dir(root, &dir),
        None => Ok(dir),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 建一个临时根目录，返回它的真实路径（macOS 的 /var → /private/var 也能过）。
    fn root() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let real = std::fs::canonicalize(tmp.path()).unwrap();
        (tmp, real)
    }

    #[test]
    fn policy_switches_follow_read_only_and_individual_flags() {
        let open = Policy::default();
        assert!(open.download_enabled() && open.history_delete_enabled() && open.weread_enabled());

        // read_only 一次性关掉所有会写东西的工具。
        let ro = Policy {
            read_only: true,
            ..Policy::default()
        };
        assert!(!ro.download_enabled() && !ro.history_delete_enabled() && !ro.weread_enabled());

        // 单个开关只关自己。
        let no_dl = Policy {
            disable_download: true,
            ..Policy::default()
        };
        assert!(
            !no_dl.download_enabled() && no_dl.history_delete_enabled() && no_dl.weread_enabled()
        );
    }

    #[test]
    fn expand_tilde_only_touches_bare_tilde_and_tilde_slash() {
        // 家目录是显式传入的：测试不依赖开发机上有没有家目录，也不会碰到真实的。
        let home = Path::new("/home/someone");
        assert_eq!(expand_tilde(Some(home), "~").unwrap(), home);
        assert_eq!(
            expand_tilde(Some(home), "~/books").unwrap(),
            home.join("books")
        );
        // 不是当前用户的主目录写法：原样返回，不要擅自展开。
        assert_eq!(
            expand_tilde(Some(home), "~other/books").unwrap(),
            PathBuf::from("~other/books")
        );
        assert_eq!(
            expand_tilde(Some(home), "/abs/~/x").unwrap(),
            PathBuf::from("/abs/~/x")
        );
        assert_eq!(expand_tilde(Some(home), "").unwrap(), PathBuf::from(""));
    }

    #[test]
    fn expanding_a_tilde_without_a_home_directory_is_an_error_but_other_paths_are_fine() {
        // 失败模式：没有家目录时不能猜一个目录，更不能悄悄把 `~` 当成当前目录下的文件夹名。
        let err = expand_tilde(None, "~/books").unwrap_err();
        assert!(err.contains("no home directory"), "{err}");
        assert!(expand_tilde(None, "~").is_err());
        // 不含 `~` 的路径根本不需要家目录。
        assert_eq!(
            expand_tilde(None, "/srv/books").unwrap(),
            PathBuf::from("/srv/books")
        );
        assert_eq!(
            expand_tilde(None, "~other/x").unwrap(),
            PathBuf::from("~other/x")
        );
    }

    #[test]
    fn empty_allowed_dir_means_unconfined_and_bad_ones_are_rejected() {
        assert_eq!(resolve_allowed_dir(None, "").unwrap(), None);
        assert_eq!(resolve_allowed_dir(None, "   ").unwrap(), None);

        let (_tmp, real) = root();
        assert_eq!(
            resolve_allowed_dir(None, real.to_str().unwrap()).unwrap(),
            Some(real.clone())
        );

        // 不存在的目录：启动时就报错，而不是等到第一次下载才发现。
        let missing = real.join("nope");
        assert!(resolve_allowed_dir(None, missing.to_str().unwrap()).is_err());

        // 指向文件而不是目录。
        let file = real.join("f.txt");
        std::fs::write(&file, b"x").unwrap();
        let err = resolve_allowed_dir(None, file.to_str().unwrap()).unwrap_err();
        assert!(err.contains("not a directory"), "{err}");
    }

    #[test]
    fn confine_accepts_the_root_existing_children_and_not_yet_created_paths() {
        let (_tmp, root) = root();
        std::fs::create_dir(root.join("books")).unwrap();

        assert_eq!(confine_to_dir(&root, &root).unwrap(), root);
        assert_eq!(
            confine_to_dir(&root, &root.join("books")).unwrap(),
            root.join("books")
        );
        // 还不存在的多级目录：下载会替它创建，必须放行。
        assert_eq!(
            confine_to_dir(&root, &root.join("new/deep/dir")).unwrap(),
            root.join("new/deep/dir")
        );
    }

    #[test]
    fn confine_rejects_paths_outside_the_root() {
        let (_tmp, root) = root();
        let (_other_tmp, other) = self::root();

        let err = confine_to_dir(&root, &other).unwrap_err();
        assert!(err.contains("outside the allowed directory"), "{err}");

        // 前缀相同但不是子目录：`/x/books` 不能放行 `/x/books-evil`。
        std::fs::create_dir(root.join("books")).unwrap();
        std::fs::create_dir(root.join("books-evil")).unwrap();
        let books = root.join("books");
        assert!(confine_to_dir(&books, &root.join("books-evil")).is_err());
    }

    #[test]
    fn confine_rejects_dot_dot_escapes_even_through_missing_directories() {
        let (_tmp, root) = root();
        let (_other_tmp, other) = self::root();

        // 字符串上以 root 开头，规整之后其实在 root 外面。
        let sneaky = root.join("..").join(other.file_name().unwrap());
        assert!(
            confine_to_dir(&root, &sneaky).is_err(),
            "{}",
            sneaky.display()
        );

        // 经过一个还不存在的目录再退回去。
        let via_missing = root.join("ghost/../../escape");
        assert!(confine_to_dir(&root, &via_missing).is_err());

        // 在 root 里面绕一圈再回来是合法的。
        std::fs::create_dir(root.join("a")).unwrap();
        assert_eq!(
            confine_to_dir(&root, &root.join("a/../a/b")).unwrap(),
            root.join("a/b")
        );
    }

    #[cfg(unix)]
    #[test]
    fn confine_rejects_a_symlink_inside_the_root_that_points_outside() {
        let (_tmp, root) = root();
        let (_other_tmp, other) = self::root();
        std::os::unix::fs::symlink(&other, root.join("link")).unwrap();

        // 字符串上看在 root 里面，实际落在 root 外面。
        let err = confine_to_dir(&root, &root.join("link")).unwrap_err();
        assert!(err.contains("outside the allowed directory"), "{err}");
        // 链接之后再接一段不存在的路径，同样要拒绝。
        assert!(confine_to_dir(&root, &root.join("link/new/dir")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn confine_follows_a_symlink_that_stays_inside_the_root() {
        let (_tmp, root) = root();
        std::fs::create_dir(root.join("real")).unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("alias")).unwrap();

        // 返回解开后的真实位置，而不是链接本身。
        assert_eq!(
            confine_to_dir(&root, &root.join("alias")).unwrap(),
            root.join("real")
        );
    }

    #[test]
    fn download_dir_prefers_the_request_then_config_then_root_then_cwd() {
        let (_tmp, root) = root();
        std::fs::create_dir(root.join("cfg")).unwrap();
        let cfg = root.join("cfg");

        // 不设限：dir > 配置 > 当前目录。
        assert_eq!(
            resolve_download_dir(None, Some("/somewhere"), Some(&cfg), None).unwrap(),
            PathBuf::from("/somewhere")
        );
        assert_eq!(
            resolve_download_dir(None, None, Some(&cfg), None).unwrap(),
            cfg
        );
        assert_eq!(
            resolve_download_dir(None, None, None, None).unwrap(),
            PathBuf::from(".")
        );
        // 空白的 dir 等同于没给。
        assert_eq!(
            resolve_download_dir(None, Some("  "), Some(&cfg), None).unwrap(),
            cfg
        );

        // 设限：没给 dir 也没配置时落在 allowed_dir 本身。
        assert_eq!(
            resolve_download_dir(None, None, None, Some(&root)).unwrap(),
            root
        );
        // 配置在 allowed_dir 里面：采用。
        assert_eq!(
            resolve_download_dir(None, None, Some(&cfg), Some(&root)).unwrap(),
            cfg
        );
    }

    #[test]
    fn download_dir_skips_a_configured_default_outside_the_root_instead_of_failing() {
        let (_tmp, root) = root();
        let (_other_tmp, other) = self::root();

        // agent 改不了环境变量：配置在 root 外面时回退到 root，下载照常进行。
        assert_eq!(
            resolve_download_dir(None, None, Some(&other), Some(&root)).unwrap(),
            root
        );

        // 但 agent 显式要求 root 之外的目录，必须拒绝。
        let err = resolve_download_dir(None, Some(other.to_str().unwrap()), None, Some(&root))
            .unwrap_err();
        assert!(err.contains("outside the allowed directory"), "{err}");
    }

    #[test]
    fn download_dir_does_not_create_directories() {
        let (_tmp, root) = root();
        let target = root.join("fresh/sub");
        let resolved =
            resolve_download_dir(None, Some(target.to_str().unwrap()), None, Some(&root)).unwrap();
        assert_eq!(resolved, target);
        // 写错书 ID 的下载不应该留下空目录：创建由下载本身负责。
        assert!(!target.exists());
    }
}
