//! 用户资料查询。对应 Go 版本 `internal/weread/user.go`。

use std::collections::BTreeMap;

use crate::client::{Client, clean_text};
use crate::errors::{Result, WeReadError};

/// 可能携带昵称的应答字段，按优先级排列。`"user.name"` 是一个嵌套对象
/// 字段。
const NAME_FIELDS: &[&str] = &["name", "nickName", "nick", "user.name"];

/// 已登录账户的公开资料。
#[derive(Debug, Clone, Default)]
pub struct UserInfo {
    pub name: String,
    /// 应答里出现过的字段名（只有名字，从不含值，一层嵌套写成
    /// `"parent.child"`），所以可以安全地查看一个应答长什么样。
    pub keys: Vec<String>,
}

impl Client {
    /// 从 `GET /user` 取回已登录账户的资料。
    pub async fn user_info(&self) -> Result<UserInfo> {
        let vid = self.credentials().await.vid;
        if vid.is_empty() {
            return Err(WeReadError::NotLoggedIn);
        }
        let query = [("userVid", vid)];
        let raw: BTreeMap<String, serde_json::Value> = self
            .call_json(reqwest::Method::GET, "/user", &query, None)
            .await?;

        let fields = flatten_fields(&raw);
        let mut keys: Vec<String> = fields.keys().cloned().collect();
        keys.sort();

        let mut name = String::new();
        for field in NAME_FIELDS {
            if let Some(serde_json::Value::String(s)) = fields.get(*field) {
                let cleaned = clean_name_text(s);
                if !cleaned.is_empty() {
                    name = cleaned;
                    break;
                }
            }
        }
        Ok(UserInfo { name, keys })
    }

    /// 取回昵称并存进客户端的凭证里，发生变化时保存。返回当前昵称。
    pub async fn update_name(&self) -> Result<String> {
        let info = self.user_info().await?;
        if info.name.is_empty() {
            return Ok(self.credentials().await.name);
        }
        self.set_credentials_name(info.name).await
    }
}

fn clean_name_text(s: &str) -> String {
    clean_text(&s.replace('\n', " "))
}

/// 把顶层字段，以及顶层对象字段的子字段（写成 `"parent.child"`），映射
/// 到它们的原始值。
fn flatten_fields(
    raw: &BTreeMap<String, serde_json::Value>,
) -> BTreeMap<String, serde_json::Value> {
    let mut out = BTreeMap::new();
    for (name, value) in raw {
        let name = clean_text(name);
        out.insert(name.clone(), value.clone());
        if let serde_json::Value::Object(nested) = value {
            for (child, v) in nested {
                out.insert(format!("{name}.{}", clean_text(child)), v.clone());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flatten_fields_adds_one_level_of_nesting() {
        let mut raw = BTreeMap::new();
        raw.insert("name".to_string(), serde_json::json!("Alice"));
        raw.insert(
            "user".to_string(),
            serde_json::json!({"name": "Bob", "id": 1}),
        );
        let flat = flatten_fields(&raw);
        assert_eq!(flat.get("name").unwrap(), &serde_json::json!("Alice"));
        assert_eq!(flat.get("user.name").unwrap(), &serde_json::json!("Bob"));
        assert_eq!(flat.get("user.id").unwrap(), &serde_json::json!(1));
    }

    #[test]
    fn clean_name_text_collapses_newlines() {
        assert_eq!(clean_name_text("Alice\nSmith"), "Alice Smith");
    }
}
