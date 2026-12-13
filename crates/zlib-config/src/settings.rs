//! 生效设置：把"已保存的配置文件"和"环境变量"合并成一份带来源的最终结果。
//!
//! # 解决什么问题
//!
//! 以前"主题现在到底是什么、从哪来的"这类问题，每个调用方各自回答：先读环境变量，
//! 没有再读配置文件；TUI 想显示"被环境变量覆盖"，又得自己再读一遍环境。优先级规则散落在
//! `SettingsService` 的七八个静态方法里，每个方法各自 `load_config()`、各自读 `std::env`。
//!
//! 现在 [`Settings::resolve`] 是一个**纯函数**：输入一份已经加载好的 [`Config`] 和一份
//! [`EnvSnapshot`]，输出一份生效设置，每一项都带着它的来源（[`Source`]）。
//! 不读磁盘、不读环境，所以可以直接用表驱动测试覆盖所有优先级组合。
//!
//! # 优先级
//!
//! 环境变量 > 配置文件 > 默认值。环境变量用于"临时覆盖，不改动已保存的偏好"
//! （与 Go 版本的 `ZLIB_THEME` / `ZLIB_DOWNLOAD_DIR` 一致）。
//! 命令行参数这一层以后由前端自己叠加，所以 [`Source`] 暂时只有三种取值。
//!
//! # 这是一份快照
//!
//! `Settings` 描述的是"解析那一刻"的设置。用户在界面里保存了新的偏好之后，
//! 需要重新读取配置文件、重新 `resolve` 一次才能看到新值。

use std::path::PathBuf;

use crate::env::{ENV_COVERS, ENV_DOWNLOAD_DIR, ENV_DOWNLOAD_RETRIES, ENV_THEME, EnvSnapshot};
use crate::proxy::ProxySettings;
use crate::session::Config;

/// 一个设置值从哪来。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// 没有任何人设置过，使用内置默认。
    Default,
    /// 来自 `config.json`（用户保存的偏好）。
    File,
    /// 来自环境变量（临时覆盖）。
    Env,
}

/// 一个带来源的设置值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sourced<T> {
    pub value: T,
    pub source: Source,
}

impl<T> Sourced<T> {
    fn new(value: T, source: Source) -> Self {
        Self { value, source }
    }

    /// 这个值是不是被环境变量覆盖的。设置页据此显示"当前由环境变量决定"的提示，
    /// 并告诉用户：在界面里保存的值要等环境变量取消后才会生效。
    pub fn is_from_env(&self) -> bool {
        self.source == Source::Env
    }
}

#[derive(Debug, Clone)]
pub struct Settings {
    /// 主题名。校验由前端负责（它拥有主题表）。
    pub theme: Option<Sourced<String>>,
    /// 默认下载目录；`None` 表示未设置（调用方回退到当前目录）。
    pub download_dir: Option<Sourced<PathBuf>>,
    /// 终端界面是否显示封面。默认开。
    pub covers_enabled: Sourced<bool>,
    /// 下载失败后的重试次数。`None` 表示"用客户端自己的默认值"：默认值只在 `zlib-eapi` 里定义一份，
    /// 这里不再重复一份，避免两处悄悄不一致。
    pub download_retries: Option<Sourced<u32>>,
    /// 用户选定的首选域名（来自配置文件；`ZLIB_DOMAIN` 没有迁移，所以没有环境变量这一层）。
    pub preferred_domain: Option<String>,
    /// 用户额外信任的镜像（来自配置文件，尚未校验——校验是域名信任规则的职责）。
    pub user_mirrors: Vec<String>,
    /// 代理设置。
    pub proxy: ProxySettings,
    /// 解析过程中发现的、值得让用户知道的问题（例如环境变量写错了）。
    ///
    /// 以前这类错误是静默的：`ZLIB_DOWNLOAD_RETRIES=abc` 会悄悄回退到默认值，
    /// 用户永远不知道自己写错了。现在把它们作为数据留住，由前端决定要不要展示。
    pub warnings: Vec<String>,
}

impl Settings {
    pub fn resolve(config: &Config, env: &EnvSnapshot) -> Settings {
        let mut warnings = Vec::new();

        let theme = pick(env.get(ENV_THEME).map(str::to_string), config.theme.clone());

        let download_dir = pick(
            env.get(ENV_DOWNLOAD_DIR).map(PathBuf::from),
            config.download_dir.clone().map(PathBuf::from),
        );

        let covers_enabled = match env.get(ENV_COVERS) {
            Some(value) => Sourced::new(covers_flag(Some(value)), Source::Env),
            None => Sourced::new(true, Source::Default),
        };

        let download_retries = match env.get(ENV_DOWNLOAD_RETRIES) {
            None => None,
            Some(raw) => match raw.parse::<u32>() {
                Ok(n) => Some(Sourced::new(n, Source::Env)),
                Err(_) => {
                    warnings.push(format!(
                        "{ENV_DOWNLOAD_RETRIES}={raw:?} is not a non-negative integer; using the default"
                    ));
                    None
                }
            },
        };

        Settings {
            theme,
            download_dir,
            covers_enabled,
            download_retries,
            preferred_domain: config.domain.clone().filter(|d| !d.is_empty()),
            user_mirrors: config.user_mirrors.clone(),
            proxy: ProxySettings::from_env(env),
            warnings,
        }
    }
}

/// 环境变量优先，其次配置文件；都没有则为 `None`。
fn pick<T>(env: Option<T>, file: Option<T>) -> Option<Sourced<T>> {
    match (env, file) {
        (Some(value), _) => Some(Sourced::new(value, Source::Env)),
        (None, Some(value)) => Some(Sourced::new(value, Source::File)),
        (None, None) => None,
    }
}

/// 解析 `ZLIB_COVERS`：只有明确写了"关"的值才关闭，其它（包括没设置、写错）都保持默认开启。
/// 与旧的 `SettingsService::covers_enabled` 行为一致。
fn covers_flag(value: Option<&str>) -> bool {
    !matches!(
        value.map(str::to_ascii_lowercase).as_deref(),
        Some("off" | "0" | "false" | "no" | "none" | "disable" | "disabled")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> EnvSnapshot {
        EnvSnapshot::from_pairs(pairs.iter().copied())
    }

    fn resolve(config: &Config, pairs: &[(&str, &str)]) -> Settings {
        Settings::resolve(config, &env(pairs))
    }

    // ---- 优先级：环境变量 > 配置文件 > 默认 --------------------------------

    #[test]
    fn theme_prefers_env_then_file_then_nothing() {
        let saved = Config {
            theme: Some("light".into()),
            ..Config::default()
        };

        let both = resolve(&saved, &[(ENV_THEME, "dark")]).theme.unwrap();
        assert_eq!((both.value.as_str(), both.source), ("dark", Source::Env));

        let file_only = resolve(&saved, &[]).theme.unwrap();
        assert_eq!(
            (file_only.value.as_str(), file_only.source),
            ("light", Source::File)
        );

        let env_only = resolve(&Config::default(), &[(ENV_THEME, "dark")])
            .theme
            .unwrap();
        assert_eq!(
            (env_only.value.as_str(), env_only.source),
            ("dark", Source::Env)
        );

        assert!(resolve(&Config::default(), &[]).theme.is_none());
    }

    #[test]
    fn download_dir_prefers_env_then_file_then_nothing() {
        let saved = Config {
            download_dir: Some("/saved".into()),
            ..Config::default()
        };

        let overridden = resolve(&saved, &[(ENV_DOWNLOAD_DIR, "/from-env")])
            .download_dir
            .unwrap();
        assert_eq!(overridden.value, PathBuf::from("/from-env"));
        assert!(overridden.is_from_env());

        let from_file = resolve(&saved, &[]).download_dir.unwrap();
        assert_eq!(from_file.value, PathBuf::from("/saved"));
        assert_eq!(from_file.source, Source::File);
        assert!(!from_file.is_from_env());

        assert!(resolve(&Config::default(), &[]).download_dir.is_none());
    }

    #[test]
    fn a_blank_env_value_falls_back_to_the_saved_value() {
        // 这正是"空白等于未设置"在设置层的体现：`ZLIB_THEME="  "` 不应该盖掉用户保存的主题。
        let saved = Config {
            theme: Some("light".into()),
            download_dir: Some("/saved".into()),
            ..Config::default()
        };
        let s = resolve(&saved, &[(ENV_THEME, "   "), (ENV_DOWNLOAD_DIR, "")]);
        assert_eq!(s.theme.unwrap().source, Source::File);
        assert_eq!(s.download_dir.unwrap().source, Source::File);
    }

    #[test]
    fn env_values_are_trimmed_before_use() {
        let s = resolve(
            &Config::default(),
            &[(ENV_THEME, "  dark "), (ENV_DOWNLOAD_DIR, " /tmp/books ")],
        );
        assert_eq!(s.theme.unwrap().value, "dark");
        assert_eq!(s.download_dir.unwrap().value, PathBuf::from("/tmp/books"));
    }

    // ---- 封面开关 ----------------------------------------------------------

    #[test]
    fn covers_default_to_on_and_only_an_explicit_off_value_disables_them() {
        let default = resolve(&Config::default(), &[]).covers_enabled;
        assert!(default.value);
        assert_eq!(default.source, Source::Default);

        for off in [
            "off", "OFF", "0", "false", "False", "no", "NO", "none", "disable", "Disabled",
        ] {
            let c = resolve(&Config::default(), &[(ENV_COVERS, off)]).covers_enabled;
            assert!(!c.value, "{off}");
            assert_eq!(c.source, Source::Env, "{off}");
        }
        // 乱写的值保持默认开启：宁可多显示封面，也不要因为手滑把功能关掉。
        for on in ["on", "1", "true", "yes", "banana"] {
            assert!(
                resolve(&Config::default(), &[(ENV_COVERS, on)])
                    .covers_enabled
                    .value,
                "{on}"
            );
        }
    }

    // ---- 重试次数 ----------------------------------------------------------

    #[test]
    fn retries_are_unset_unless_the_env_provides_a_valid_number() {
        let none = resolve(&Config::default(), &[]);
        assert!(none.download_retries.is_none());
        assert!(none.warnings.is_empty());

        for (raw, expected) in [("5", 5), (" 7 ", 7), ("0", 0), ("+3", 3)] {
            let s = resolve(&Config::default(), &[(ENV_DOWNLOAD_RETRIES, raw)]);
            let retries = s.download_retries.unwrap();
            assert_eq!(retries.value, expected, "{raw:?}");
            assert_eq!(retries.source, Source::Env, "{raw:?}");
            assert!(s.warnings.is_empty(), "{raw:?}");
        }
    }

    #[test]
    fn an_invalid_retry_count_falls_back_to_the_default_and_leaves_a_warning() {
        for bad in ["abc", "-1", "1.5", "3x"] {
            let s = resolve(&Config::default(), &[(ENV_DOWNLOAD_RETRIES, bad)]);
            assert!(s.download_retries.is_none(), "{bad}");
            assert_eq!(s.warnings.len(), 1, "{bad}");
            assert!(s.warnings[0].contains(ENV_DOWNLOAD_RETRIES), "{bad}");
            assert!(s.warnings[0].contains(bad), "{bad}");
        }
    }

    #[test]
    fn a_blank_retry_count_is_unset_and_does_not_warn() {
        let s = resolve(&Config::default(), &[(ENV_DOWNLOAD_RETRIES, "  ")]);
        assert!(s.download_retries.is_none());
        assert!(s.warnings.is_empty());
    }

    // ---- 只来自配置文件的项 -------------------------------------------------

    #[test]
    fn file_only_settings_are_passed_through() {
        let saved = Config {
            domain: Some("https://z-lib.gd".into()),
            user_mirrors: vec!["a.example".into(), "b.example".into()],
            ..Config::default()
        };
        let s = resolve(&saved, &[]);
        assert_eq!(s.preferred_domain.as_deref(), Some("https://z-lib.gd"));
        assert_eq!(s.user_mirrors, ["a.example", "b.example"]);
    }

    #[test]
    fn an_empty_preferred_domain_in_the_file_counts_as_unset() {
        let saved = Config {
            domain: Some(String::new()),
            ..Config::default()
        };
        assert_eq!(resolve(&saved, &[]).preferred_domain, None);
    }

    // ---- 代理与脱敏 ---------------------------------------------------------

    #[test]
    fn proxy_settings_come_from_the_same_snapshot() {
        let s = resolve(
            &Config::default(),
            &[("ZLIB_PROXY", "http://127.0.0.1:7890")],
        );
        assert_eq!(s.proxy.explicit(), Some("http://127.0.0.1:7890"));
        assert!(s.proxy.in_effect());
    }

    #[test]
    fn debug_output_of_the_whole_settings_hides_proxy_credentials() {
        let s = resolve(
            &Config::default(),
            &[
                ("ZLIB_PROXY", "http://user:hunter2@127.0.0.1:7890"),
                ("SECRET_TOKEN", "abc123"),
            ],
        );
        let printed = format!("{s:?}");
        assert!(!printed.contains("hunter2"), "{printed}");
        assert!(!printed.contains("abc123"), "{printed}");
        assert!(printed.contains("127.0.0.1:7890"), "{printed}");
    }

    #[test]
    fn a_clean_environment_produces_no_warnings() {
        let s = resolve(
            &Config::default(),
            &[
                (ENV_THEME, "dark"),
                (ENV_COVERS, "off"),
                (ENV_DOWNLOAD_RETRIES, "2"),
            ],
        );
        assert!(s.warnings.is_empty());
    }
}
