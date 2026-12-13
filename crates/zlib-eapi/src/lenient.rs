//! 宽容的反序列化函数：服务端 JSON 里的 `null`、数字当字符串、类型漂移，都不应该让整页结果解析失败。
//!
//! 背景：Go 的 `encoding/json` 把 `null` 静默当零值，所以 Go 版本从没遇到过问题；
//! serde 的 `#[serde(default)]` 只处理“字段缺失”，**不处理显式的 `null`**，
//! 于是真实服务器返回的 `"publisher": null` 会让整个搜索/历史/下载链接解析报
//! `invalid type: null, expected a string`——一本书的一个字段就能让几十本书全部不可见。
//!
//! 原则：这些字段都是“展示用”的，缺失或类型不对时退化成空值，比让整个请求失败对用户更有用。
//! 真正关键的字段（`success`、`id` 的回退、`hash`）仍由调用方显式校验。

use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::eapi::{RawBook, eapi_scalar_to_string};

/// 字符串字段：`null`→空串；数字/布尔→它们的文本；对象/数组→空串。
pub(crate) fn string<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(eapi_scalar_to_string(&Value::deserialize(d)?))
}

/// 无符号整数字段：`null`→0；数字取整并限幅；数字字符串解析；其它→0。
pub(crate) fn uint<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Number(n) => n
            .as_u64()
            .map(|v| v.min(u64::from(u32::MAX)) as u32)
            .or_else(|| {
                n.as_f64()
                    .filter(|f| *f >= 0.0)
                    .map(|f| f.min(f64::from(u32::MAX)) as u32)
            })
            .unwrap_or(0),
        Value::String(s) => s.trim().parse().unwrap_or(0),
        _ => 0,
    })
}

/// 字符串列表：`null`→空；数组里的元素按标量转文本并丢掉空项；单个字符串当作只有一项。
pub(crate) fn strings<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Array(items) => items
            .iter()
            .map(eapi_scalar_to_string)
            .filter(|s| !s.is_empty())
            .collect(),
        Value::String(s) if !s.is_empty() => vec![s],
        _ => Vec::new(),
    })
}

/// 书籍列表：`null`→空；数组里 `null` 或不是对象的元素直接跳过——
/// 一个坏条目不应该让同一页的其它书都看不见。
pub(crate) fn books<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<RawBook>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Array(items) => items
            .into_iter()
            .filter_map(|v| serde_json::from_value::<RawBook>(v).ok())
            .collect(),
        _ => Vec::new(),
    })
}

/// 嵌套对象：`null`→默认值（例如 `"pagination": null`、`"file": null`）。
pub(crate) fn or_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}
