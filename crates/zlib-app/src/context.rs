//! 应用上下文：用例运行所需的**全部外部事实**，收在一个值里。
//!
//! # 为什么需要它
//!
//! 以前各个服务靠三样隐式的全局事实工作：
//!
//! 1. **配置目录在哪**：每次调用都自己去解析 `~/.config/zlib`（读 `HOME`）；
//! 2. **环境变量是什么**：`SettingsService` 读主题和下载目录，`ClientBuilder::default` 读代理和重试次数，
//!    封面和域名探测又各读一遍代理，同一个变量在不同地方被不同的规则解释；
//! 3. **用户信任了哪些镜像**：一张进程级的全局表，任何会解析域名的入口都必须先调用
//!    `install_user_mirrors()`，漏一处，已保存的镜像域名就会被当成"不在允许列表"而拒绝。
//!
//! 这些事实现在都是 [`AppContext`] 的字段或由它推出来：配置目录是 [`ConfigStore`]，
//! 环境是启动器读一次交进来的 [`EnvSnapshot`]，信任的镜像在用到的时候**从当前配置现算**
//! （[`AppContext::trusted_mirrors`]），不再有全局表，也就没有"忘记安装"这种事。
//!
//! # 不缓存任何配置
//!
//! 设置、镜像、会话都在每次使用时重新读文件，和以前每个服务各自 `load_config()` 的行为一致。
//! 所以 `AppContext` 本身不可变：没有锁，没有"忘记刷新"，克隆只复制一个 `Arc`。
//! 代价是每次多读一个很小的 JSON；换来的是：别的进程（比如另一个终端里的 `zlib login`）
//! 改了配置，长期运行的 MCP 服务器下一次调用就能看到，不用重启。
//!
//! # 谁来构造它
//!
//! 整个工作区只有启动器的 `main` 读进程环境：它读一次环境、打开真实的配置目录，
//! 用 [`AppContext::bootstrap`] 构造上下文，再把 `&AppContext` 显式交给三个前端
//! （命令行、TUI、MCP）。前端和页面通过 `ctx.settings()`、`ctx.login()`、`ctx.domains()`、
//! `ctx.weread()`、`ctx.downloads()` 使用各个服务，**没有任何全局的"默认上下文"**：
//! 一个函数需要什么，就在签名里写出来。
//!
//! 测试里用 [`AppContext::for_tests`] 得到一个与真实 `~/.config` 完全隔离的上下文。

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use zlib_config::{Config, ConfigStore, EnvSnapshot, Settings};
use zlib_domain::{AllowedDomain, DomainError, RemoteError, TrustedMirrors};
use zlib_eapi::ClientBuilder;

use crate::domain_service::DomainApi;
use crate::download_service::DownloadApi;
use crate::errors::{AppError, Result};
use crate::login_service::LoginApi;
use crate::settings_service::SettingsApi;
use crate::update_service::UpdateApi;
use crate::weread_service::WeReadApi;

/// 用例的运行环境。克隆很便宜（共享同一个 `Arc`）。
#[derive(Clone)]
pub struct AppContext {
    inner: Arc<Inner>,
}

struct Inner {
    store: ConfigStore,
    env: EnvSnapshot,
    home: Option<PathBuf>,
}

impl AppContext {
    pub fn new(store: ConfigStore, env: EnvSnapshot, home: Option<PathBuf>) -> Self {
        Self {
            inner: Arc::new(Inner { store, env, home }),
        }
    }

    /// 用真实的配置目录构造上下文。`env` 是调用方读到的环境变量键值对（**这里不读进程环境**——
    /// 整个工作区只有启动器的 `main` 读环境，见 `zlib-config::env`）。
    ///
    /// 会顺带完成旧配置位置的迁移（每个进程一次，见 `ConfigStore::open_default`），
    /// 所以应该在启动阶段调用，而不是藏在第一次读配置的深处。
    /// 找不到家目录时返回错误。
    pub fn bootstrap<I, K, V>(env: I) -> Result<Self>
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: AsRef<str>,
    {
        let store = ConfigStore::open_default()?;
        Ok(Self::new(
            store,
            EnvSnapshot::from_pairs(env),
            zlib_config::home_dir(),
        ))
    }

    /// 一个与真实 `~/.config` 完全隔离的上下文：配置放在 `root/zlib`，家目录是 `root/home`，
    /// 环境是空的。`root` 通常是一个临时目录，调用方要让它活得比上下文久。
    ///
    /// 只供测试使用，但不加 `#[cfg(test)]`：前端 crate 的测试也要用它。
    pub fn for_tests(root: &Path) -> Self {
        Self::for_tests_with_env(root, std::iter::empty::<(&str, &str)>())
    }

    /// 同 [`AppContext::for_tests`]，并指定环境变量（例如 `("ZLIB_PROXY", "http://127.0.0.1:7890")`），
    /// 这样测试不必去改进程环境。
    pub fn for_tests_with_env<I, K, V>(root: &Path, env: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: AsRef<str>,
    {
        Self::new(
            ConfigStore::at(root.join("zlib")),
            EnvSnapshot::from_pairs(env),
            Some(root.join("home")),
        )
    }

    // ---- 基础事实 ------------------------------------------------------------

    /// 配置存储（会话、偏好配置、WeRead 凭证所在的目录）。
    pub fn store(&self) -> &ConfigStore {
        &self.inner.store
    }

    /// 启动器读到的环境快照。
    pub fn env(&self) -> &EnvSnapshot {
        &self.inner.env
    }

    /// 家目录。浏览器 cookie 路径里的 `~`、目录选择器的起点都用它，不再各自去读 `HOME`。
    pub fn home_dir(&self) -> Option<&Path> {
        self.inner.home.as_deref()
    }

    /// 展开开头的 `~`，家目录取自本上下文。
    pub fn expand_tilde(&self, raw: &str) -> PathBuf {
        crate::cookies::expand_tilde_with(self.home_dir(), raw)
    }

    // ---- 配置与设置 ----------------------------------------------------------

    /// 读取偏好配置。文件损坏时返回错误——需要把错误告诉用户的调用方用这个。
    pub fn config(&self) -> Result<Config> {
        Ok(self.inner.store.load_config()?)
    }

    /// 读取偏好配置，损坏时按"全部未设置"处理。读取类的便捷方法（主题、下载目录……）沿用以前的行为：
    /// 一份坏掉的配置文件不应该让界面连主题都显示不出来。写入类操作不走这条路，会老老实实报错。
    pub(crate) fn config_lenient(&self) -> Config {
        self.inner.store.load_config().unwrap_or_default()
    }

    /// 当前生效的设置：已保存的配置与环境变量合并，每项带来源。每次调用都重新读配置文件。
    pub fn resolved_settings(&self) -> Settings {
        Settings::resolve(&self.config_lenient(), &self.inner.env)
    }

    /// 用户当前信任的镜像，从当前配置现算。这就是以前那张全局表的替代品：
    /// 没有"安装"这一步，也就没有"漏装"。配置损坏时按"没有额外信任的镜像"处理（内置域名照常可用）。
    pub fn trusted_mirrors(&self) -> TrustedMirrors {
        TrustedMirrors::from_origins(&self.config_lenient().user_mirrors).0
    }

    /// 校验一个域名是否允许访问：内置域名，或用户当前信任的镜像。
    pub fn parse_domain(&self, raw: &str) -> Result<AllowedDomain> {
        zlib_domain::parse_allowed_domain(raw, &self.trusted_mirrors()).map_err(domain_error)
    }

    /// 按当前设置构造 Z-Library 客户端的 builder：代理、环境代理标志、重试次数都显式给出，
    /// 不再让 `ClientBuilder` 自己去读环境变量。
    pub fn client_builder(&self) -> ClientBuilder {
        let settings = self.resolved_settings();
        let mut builder = ClientBuilder::new().ambient_proxy(settings.proxy.ambient());
        if let Some(proxy) = settings.proxy.explicit() {
            builder = builder.proxy(proxy);
        }
        if let Some(retries) = settings.download_retries {
            builder = builder.download_retries(retries.value);
        }
        builder
    }

    // ---- 绑定到本上下文的服务 --------------------------------------------------

    pub fn settings(&self) -> SettingsApi<'_> {
        SettingsApi::new(self)
    }

    pub fn login(&self) -> LoginApi<'_> {
        LoginApi::new(self)
    }

    pub fn domains(&self) -> DomainApi<'_> {
        DomainApi::new(self)
    }

    pub fn weread(&self) -> WeReadApi<'_> {
        WeReadApi::new(self)
    }

    pub fn downloads(&self) -> DownloadApi<'_> {
        DownloadApi::new(self)
    }

    pub fn update(&self) -> UpdateApi<'_> {
        UpdateApi::new(self)
    }
}

fn domain_error(err: DomainError) -> AppError {
    AppError::Remote(RemoteError::Domain(err))
}

/// 只打印配置目录、环境变量**名**和家目录——环境里可能有带账号密码的代理地址。
impl fmt::Debug for AppContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppContext")
            .field("config_dir", &self.inner.store.dir())
            .field("env", &self.inner.env)
            .field("home", &self.inner.home)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(env: &[(&str, &str)]) -> (tempfile::TempDir, AppContext) {
        let root = tempfile::tempdir().unwrap();
        let ctx = AppContext::for_tests_with_env(root.path(), env.iter().copied());
        (root, ctx)
    }

    // ---- 镜像信任：不再有"安装"这一步 ----------------------------------------

    #[test]
    fn a_saved_mirror_is_trusted_at_once_and_forgotten_at_once() {
        // 这就是全局表 + `install_user_mirrors` 的失败模式：漏掉安装，已保存的镜像域名就被拒绝。
        // 现在信任关系直接从当前配置现算，加和删都立刻生效，没有任何需要记得调用的步骤。
        let (_root, ctx) = context(&[]);
        assert!(ctx.parse_domain("https://mirror.example").is_err());

        ctx.settings().add_user_mirror("mirror.example").unwrap();
        assert_eq!(
            ctx.parse_domain("https://mirror.example").unwrap().as_str(),
            "https://mirror.example"
        );

        ctx.settings()
            .remove_user_mirror("https://mirror.example")
            .unwrap();
        assert!(ctx.parse_domain("https://mirror.example").is_err());
    }

    #[test]
    fn another_process_editing_the_config_is_seen_without_a_restart() {
        // 长期运行的 MCP 服务器：用户在另一个终端里添加了镜像，下一次调用就应该认。
        let (_root, ctx) = context(&[]);
        assert!(ctx.parse_domain("https://late.example").is_err());
        ctx.store()
            .update_config(|c| c.user_mirrors.push("https://late.example".into()))
            .unwrap();
        assert!(ctx.parse_domain("https://late.example").is_ok());
    }

    #[test]
    fn contexts_with_different_directories_do_not_share_trust() {
        let (_a_root, a) = context(&[]);
        let (_b_root, b) = context(&[]);
        a.settings().add_user_mirror("only-in-a.example").unwrap();
        assert!(a.parse_domain("https://only-in-a.example").is_ok());
        assert!(b.parse_domain("https://only-in-a.example").is_err());
    }

    #[test]
    fn builtin_domains_are_always_trusted() {
        let (_root, ctx) = context(&[]);
        assert!(ctx.parse_domain("https://z-lib.gd").is_ok());
    }

    #[test]
    fn a_corrupt_config_still_trusts_builtin_domains_reads_as_unset_and_refuses_writes() {
        // 失败模式：配置文件被手改坏了。读取类的操作退化为"未设置"（界面照样能打开），
        // 内置域名照常可用，但写入必须报错，不能拿一份空配置把用户的文件盖掉。
        let (_root, ctx) = context(&[]);
        std::fs::create_dir_all(ctx.store().dir()).unwrap();
        std::fs::write(ctx.store().config_path(), b"{ not json").unwrap();

        assert!(ctx.parse_domain("https://z-lib.gd").is_ok());
        assert!(ctx.resolved_settings().theme.is_none());
        assert!(matches!(ctx.config(), Err(AppError::Config(_))));
        assert!(matches!(
            ctx.settings().set_theme("nord"),
            Err(AppError::Config(_))
        ));
        assert_eq!(
            std::fs::read(ctx.store().config_path()).unwrap(),
            b"{ not json"
        );
    }

    // ---- 客户端 builder：代理与重试来自设置 ------------------------------------

    #[tokio::test]
    async fn a_blank_zlib_proxy_no_longer_breaks_client_construction() {
        // 以前 `ZLIB_PROXY=""` 会得到 Some("")，`Proxy::all("")` 失败，客户端构造直接报错。
        let (_root, ctx) = context(&[("ZLIB_PROXY", "   ")]);
        assert!(ctx.client_builder().build().is_ok());
    }

    #[tokio::test]
    async fn a_malformed_proxy_is_reported_when_the_client_is_built() {
        let (_root, ctx) = context(&[("ZLIB_PROXY", "not a proxy url")]);
        assert!(ctx.client_builder().build().is_err());
    }

    #[tokio::test]
    async fn a_valid_proxy_environment_and_retry_count_build_a_client() {
        let (_root, ctx) = context(&[
            ("ZLIB_PROXY", "http://127.0.0.1:7890"),
            ("ALL_PROXY", "socks5://127.0.0.1:1080"),
            ("ZLIB_DOWNLOAD_RETRIES", "9"),
        ]);
        assert!(ctx.client_builder().build().is_ok());
    }

    #[test]
    fn debug_output_never_contains_proxy_credentials() {
        let (_root, ctx) = context(&[("ZLIB_PROXY", "http://user:hunter2@127.0.0.1:7890")]);
        let printed = format!("{ctx:?}");
        assert!(!printed.contains("hunter2"), "{printed}");
        assert!(printed.contains("ZLIB_PROXY"), "{printed}");
    }

    #[test]
    fn tilde_expansion_uses_the_context_home_not_the_real_one() {
        let (root, ctx) = context(&[]);
        assert_eq!(
            ctx.expand_tilde("~/books"),
            root.path().join("home").join("books")
        );
        assert_eq!(ctx.expand_tilde("~"), root.path().join("home"));
        assert_eq!(ctx.expand_tilde("/abs/x"), PathBuf::from("/abs/x"));
    }
}
