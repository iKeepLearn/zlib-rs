//! 工具参数：同一份声明既生成 JSON Schema，又负责校验输入。
//!
//! Go 版本用 `jsonschema.For[T]` 从结构体生成 Schema，再靠 SDK 校验，校验失败时
//! 再用一个中间件把 SDK 那种 `maximum: 99/1 is greater than 50.000000` 的报错
//! 改写成 agent 看得懂的话（`argumentConstraints`）。
//!
//! 这里反过来：参数只声明一次（[`ArgSpec`]），Schema 和校验都从它派生，所以
//! **两者不可能不一致**——不会出现 Schema 说 `count` 最大 50、代码里却放行 99。
//! 校验失败的文字也直接对着 agent 写：说清楚是哪个参数、要什么样的值。
//!
//! 校验错误会作为"工具执行错误"（`isError: true`）返回，而不是 JSON-RPC 协议错误：
//! 这样模型能看到报错并自己改正参数重试。

use serde_json::{Map, Value, json};

/// 参数的类型与取值约束。
#[derive(Debug, Clone)]
pub enum ArgKind {
    /// 字符串。必填时还要求去掉首尾空白后非空；可选时空串视为没给。
    Str,
    /// 整数，闭区间 `[min, max]`。
    Int {
        min: i64,
        max: i64,
    },
    /// 年份：`0`（表示不设置）或 1000–9999 的四位年份，与 Go 版本的 schema 一致。
    Year,
    Bool,
    /// 字符串数组。
    StrList,
}

#[derive(Debug, Clone)]
pub struct ArgSpec {
    pub name: &'static str,
    pub kind: ArgKind,
    pub required: bool,
    pub description: String,
    /// 只写进 Schema 提示模型可选值，**不在校验里强制**：取值是否合法由各工具
    /// 用领域类型的 `parse` 判断，那里有"大小写不敏感、接受别名"的规则，
    /// 校验里再卡一遍就会和它打架。
    pub choices: Option<Vec<String>>,
    /// Schema 里的 `default` 提示（实际默认值由工具实现应用）。
    pub default: Option<i64>,
    /// 为 `false` 时这个参数被**接受但不在 Schema 里公布**。用于被策略关掉的功能：
    /// 例如 `--disable-weread` 时 `send_to_weread` 不出现在 Schema 里，但 agent 如果
    /// 硬要传，应该得到一句明确的"已被禁用"，而不是一句含糊的"未知参数"。
    pub advertised: bool,
}

impl ArgSpec {
    fn new(
        name: &'static str,
        kind: ArgKind,
        required: bool,
        description: impl Into<String>,
    ) -> Self {
        Self {
            name,
            kind,
            required,
            description: description.into(),
            choices: None,
            default: None,
            advertised: true,
        }
    }

    pub fn required_str(name: &'static str, description: impl Into<String>) -> Self {
        Self::new(name, ArgKind::Str, true, description)
    }

    pub fn optional_str(name: &'static str, description: impl Into<String>) -> Self {
        Self::new(name, ArgKind::Str, false, description)
    }

    pub fn optional_int(
        name: &'static str,
        min: i64,
        max: i64,
        description: impl Into<String>,
    ) -> Self {
        Self::new(name, ArgKind::Int { min, max }, false, description)
    }

    pub fn optional_year(name: &'static str, description: impl Into<String>) -> Self {
        Self::new(name, ArgKind::Year, false, description)
    }

    pub fn optional_bool(name: &'static str, description: impl Into<String>) -> Self {
        Self::new(name, ArgKind::Bool, false, description)
    }

    pub fn optional_str_list(name: &'static str, description: impl Into<String>) -> Self {
        Self::new(name, ArgKind::StrList, false, description)
    }

    pub fn with_choices(mut self, choices: Vec<String>) -> Self {
        self.choices = Some(choices);
        self
    }

    pub fn with_default(mut self, default: i64) -> Self {
        self.default = Some(default);
        self
    }

    pub fn hidden_unless(mut self, advertised: bool) -> Self {
        self.advertised = advertised;
        self
    }

    /// 这个参数在 Schema 里的样子。
    fn schema(&self) -> Value {
        let mut prop = match &self.kind {
            ArgKind::Str => {
                let mut p = json!({ "type": "string" });
                if self.required {
                    p["minLength"] = json!(1);
                }
                p
            }
            ArgKind::Int { min, max } => {
                let mut p = json!({ "type": "integer", "minimum": min });
                // i64::MAX 当作"没有上限"，不写进 Schema（9223372036854775807 对模型毫无意义）。
                if *max != i64::MAX {
                    p["maximum"] = json!(max);
                }
                p
            }
            ArgKind::Year => json!({
                "type": "integer",
                "anyOf": [{ "const": 0 }, { "minimum": 1000, "maximum": 9999 }],
            }),
            ArgKind::Bool => json!({ "type": "boolean" }),
            ArgKind::StrList => json!({ "type": "array", "items": { "type": "string" } }),
        };
        prop["description"] = json!(self.description);
        if let Some(choices) = &self.choices {
            prop["enum"] = json!(choices);
        }
        if let Some(default) = self.default {
            prop["default"] = json!(default);
        }
        prop
    }

    /// 校验失败时对 agent 说的约束，措辞和 Go 版本的 `argumentConstraints` 对齐。
    fn constraint(&self) -> String {
        match &self.kind {
            ArgKind::Str if self.required => "must not be empty".to_string(),
            ArgKind::Str => "must be a string".to_string(),
            ArgKind::Int { min, max } if *max == i64::MAX => format!("must be {min} or greater"),
            ArgKind::Int { min, max } => format!("must be between {min} and {max}"),
            ArgKind::Year => "must be 0 (unset) or a year from 1000 to 9999".to_string(),
            ArgKind::Bool => "must be true or false".to_string(),
            ArgKind::StrList => "must be an array of strings".to_string(),
        }
    }
}

/// 整个工具的输入 Schema。无参工具也会带上 `"properties": {}`——有些严格的
/// 客户端 / 工具调用校验器要求 object 类型必须有 properties。
pub fn input_schema(specs: &[ArgSpec]) -> Value {
    let mut properties = Map::new();
    let mut required = Vec::new();
    for spec in specs.iter().filter(|s| s.advertised) {
        properties.insert(spec.name.to_string(), spec.schema());
        if spec.required {
            required.push(json!(spec.name));
        }
    }
    let mut schema = json!({
        "type": "object",
        "properties": properties,
        // 拒绝多余参数：agent 拼错参数名时要报错，而不是悄悄忽略然后用默认值执行。
        "additionalProperties": false,
    });
    if !required.is_empty() {
        schema["required"] = Value::Array(required);
    }
    schema
}

/// 校验通过的参数。字段只会被 [`validate`] 填入，类型和范围已经查过，
/// 所以下面这些取值方法不会再失败，也不需要再做范围检查。
#[derive(Debug, Default)]
pub struct Args(Map<String, Value>);

impl Args {
    /// 字符串参数（已去掉首尾空白）。可选且未给 / 为空时是 `None`。
    pub fn str(&self, name: &str) -> Option<&str> {
        self.0.get(name).and_then(Value::as_str)
    }

    /// 必填字符串参数。必填项已经由 [`validate`] 保证存在且非空。
    pub fn required_str(&self, name: &str) -> &str {
        self.str(name).unwrap_or_default()
    }

    pub fn int(&self, name: &str) -> Option<i64> {
        self.0.get(name).and_then(Value::as_i64)
    }

    pub fn bool(&self, name: &str) -> bool {
        self.0.get(name).and_then(Value::as_bool).unwrap_or(false)
    }

    pub fn str_list(&self, name: &str) -> Vec<String> {
        self.0
            .get(name)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// 按声明校验 `arguments`。缺省 / `null` 视为空对象（无参工具的客户端常这么发）。
pub fn validate(specs: &[ArgSpec], raw: Option<Value>) -> Result<Args, String> {
    let map = match raw {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(map)) => map,
        Some(_) => return Err("invalid arguments: expected a JSON object".to_string()),
    };

    // 先查未知参数。错误里列出可用的，agent 一次就能改对。
    for key in map.keys() {
        if !specs.iter().any(|s| s.name == key) {
            let accepted: Vec<&str> = specs
                .iter()
                .filter(|s| s.advertised)
                .map(|s| s.name)
                .collect();
            return Err(if accepted.is_empty() {
                format!("unknown argument {key:?}: this tool takes no arguments")
            } else {
                format!(
                    "unknown argument {key:?}; accepted arguments: {}",
                    accepted.join(", ")
                )
            });
        }
    }

    let mut out = Map::new();
    for spec in specs {
        let invalid = |why: &str| format!("invalid argument {:?}: {why}", spec.name);
        let value = match map.get(spec.name) {
            None | Some(Value::Null) => {
                if spec.required {
                    return Err(invalid(&spec.constraint()));
                }
                continue;
            }
            Some(v) => v,
        };

        match &spec.kind {
            ArgKind::Str => {
                let Some(text) = value.as_str() else {
                    return Err(invalid("must be a string"));
                };
                let text = text.trim();
                if text.is_empty() {
                    if spec.required {
                        return Err(invalid(&spec.constraint()));
                    }
                    // 可选字符串的空值等同于没给（`dir: ""`、`order: ""`）。
                    continue;
                }
                out.insert(spec.name.to_string(), json!(text));
            }
            ArgKind::Int { min, max } => {
                let Some(n) = value.as_i64() else {
                    return Err(invalid(&spec.constraint()));
                };
                if n < *min || n > *max {
                    return Err(invalid(&spec.constraint()));
                }
                out.insert(spec.name.to_string(), json!(n));
            }
            ArgKind::Year => {
                let Some(n) = value.as_i64() else {
                    return Err(invalid(&spec.constraint()));
                };
                if n != 0 && !(1000..=9999).contains(&n) {
                    return Err(invalid(&spec.constraint()));
                }
                out.insert(spec.name.to_string(), json!(n));
            }
            ArgKind::Bool => {
                let Some(b) = value.as_bool() else {
                    return Err(invalid(&spec.constraint()));
                };
                out.insert(spec.name.to_string(), json!(b));
            }
            ArgKind::StrList => {
                let items = value
                    .as_array()
                    .filter(|items| items.iter().all(Value::is_string))
                    .ok_or_else(|| invalid(&spec.constraint()))?;
                out.insert(spec.name.to_string(), Value::Array(items.clone()));
            }
        }
    }
    Ok(Args(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn specs() -> Vec<ArgSpec> {
        vec![
            ArgSpec::required_str("query", "Search keywords."),
            ArgSpec::optional_int("page", 1, i64::MAX, "Page number.").with_default(1),
            ArgSpec::optional_int("count", 1, 50, "Results per page.").with_default(10),
            ArgSpec::optional_year("from_year", "Earliest year."),
            ArgSpec::optional_bool("exact", "Exact match."),
            ArgSpec::optional_str_list("extensions", "Formats."),
            ArgSpec::optional_str("order", "Sort order.")
                .with_choices(vec!["popular".into(), "year".into()]),
        ]
    }

    fn check(v: Value) -> Result<Args, String> {
        validate(&specs(), Some(v))
    }

    #[test]
    fn schema_lists_every_advertised_argument_with_its_constraints() {
        let schema = input_schema(&specs());
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["required"], json!(["query"]));

        let props = &schema["properties"];
        assert_eq!(props["query"]["minLength"], 1);
        assert_eq!(props["page"]["minimum"], 1);
        // i64::MAX 不应该泄漏进 Schema。
        assert!(props["page"].get("maximum").is_none());
        assert_eq!(props["page"]["default"], 1);
        assert_eq!(props["count"]["maximum"], 50);
        assert_eq!(props["order"]["enum"], json!(["popular", "year"]));
        assert_eq!(props["extensions"]["items"]["type"], "string");
        assert_eq!(props["from_year"]["anyOf"][0]["const"], 0);
    }

    #[test]
    fn a_tool_without_arguments_still_has_an_empty_properties_object() {
        let schema = input_schema(&[]);
        assert_eq!(schema["properties"], json!({}));
        assert!(schema.get("required").is_none());
    }

    #[test]
    fn hidden_arguments_are_accepted_but_not_advertised() {
        let specs = vec![
            ArgSpec::optional_str("dir", "Directory."),
            ArgSpec::optional_bool("send_to_weread", "Import.").hidden_unless(false),
        ];
        let schema = input_schema(&specs);
        assert!(schema["properties"].get("send_to_weread").is_none());
        assert!(schema["properties"].get("dir").is_some());

        // 被禁用的功能仍然通过校验，由工具给出明确的"已禁用"，而不是"未知参数"。
        let args = validate(&specs, Some(json!({ "send_to_weread": true }))).unwrap();
        assert!(args.bool("send_to_weread"));
    }

    #[test]
    fn valid_arguments_are_returned_trimmed_and_typed() {
        let args = check(json!({
            "query": "  dune  ", "page": 2, "count": 50, "from_year": 0,
            "exact": true, "extensions": ["epub", "pdf"], "order": "year"
        }))
        .unwrap();
        assert_eq!(args.required_str("query"), "dune");
        assert_eq!(args.int("page"), Some(2));
        assert_eq!(args.int("count"), Some(50));
        assert_eq!(args.int("from_year"), Some(0));
        assert!(args.bool("exact"));
        assert_eq!(args.str_list("extensions"), vec!["epub", "pdf"]);
        assert_eq!(args.str("order"), Some("year"));
    }

    #[test]
    fn omitted_optionals_read_as_absent_and_null_arguments_are_an_empty_object() {
        let args = check(json!({ "query": "x" })).unwrap();
        assert_eq!(args.int("page"), None);
        assert!(!args.bool("exact"));
        assert!(args.str_list("extensions").is_empty());

        // 无参工具：客户端可能发 null 或干脆不发 arguments。
        assert!(validate(&[], None).is_ok());
        assert!(validate(&[], Some(Value::Null)).is_ok());
        assert!(validate(&[], Some(json!({}))).is_ok());
    }

    #[test]
    fn empty_optional_strings_count_as_unset_but_empty_required_ones_fail() {
        let args = check(json!({ "query": "x", "order": "   " })).unwrap();
        assert_eq!(args.str("order"), None);

        let err = check(json!({ "query": "   " })).unwrap_err();
        assert_eq!(err, r#"invalid argument "query": must not be empty"#);
    }

    #[test]
    fn missing_required_argument_says_which_one_and_what_is_needed() {
        let err = check(json!({})).unwrap_err();
        assert_eq!(err, r#"invalid argument "query": must not be empty"#);
        let err = check(json!({ "query": null })).unwrap_err();
        assert!(err.contains(r#""query""#), "{err}");
    }

    #[test]
    fn out_of_range_numbers_use_the_wording_agents_can_act_on() {
        let err = check(json!({ "query": "x", "count": 99 })).unwrap_err();
        assert_eq!(err, r#"invalid argument "count": must be between 1 and 50"#);
        let err = check(json!({ "query": "x", "count": 0 })).unwrap_err();
        assert!(err.contains("between 1 and 50"), "{err}");
        let err = check(json!({ "query": "x", "page": 0 })).unwrap_err();
        assert_eq!(err, r#"invalid argument "page": must be 1 or greater"#);
    }

    #[test]
    fn year_accepts_zero_or_a_four_digit_year_only() {
        for ok in [0, 1000, 2024, 9999] {
            assert!(
                check(json!({ "query": "x", "from_year": ok })).is_ok(),
                "{ok}"
            );
        }
        for bad in [-5, 1, 999, 10000] {
            let err = check(json!({ "query": "x", "from_year": bad })).unwrap_err();
            assert_eq!(
                err,
                r#"invalid argument "from_year": must be 0 (unset) or a year from 1000 to 9999"#
            );
        }
    }

    #[test]
    fn wrong_types_are_rejected_not_coerced() {
        // 数字写成字符串、浮点数、字符串写成数字：都不悄悄转换。
        assert!(check(json!({ "query": "x", "count": "10" })).is_err());
        assert!(check(json!({ "query": "x", "count": 10.5 })).is_err());
        assert!(check(json!({ "query": 5 })).is_err());
        assert!(check(json!({ "query": "x", "exact": "yes" })).is_err());
        let err = check(json!({ "query": "x", "extensions": "epub" })).unwrap_err();
        assert_eq!(
            err,
            r#"invalid argument "extensions": must be an array of strings"#
        );
        assert!(check(json!({ "query": "x", "extensions": ["epub", 1] })).is_err());
    }

    #[test]
    fn unknown_arguments_are_rejected_and_the_accepted_ones_are_listed() {
        let err = check(json!({ "query": "x", "colour": "red" })).unwrap_err();
        assert!(err.starts_with(r#"unknown argument "colour""#), "{err}");
        assert!(err.contains("query, page, count"), "{err}");

        let err = validate(&[], Some(json!({ "x": 1 }))).unwrap_err();
        assert!(err.contains("takes no arguments"), "{err}");
    }

    #[test]
    fn arguments_that_are_not_an_object_are_rejected() {
        assert!(validate(&specs(), Some(json!([1, 2]))).is_err());
        assert!(validate(&specs(), Some(json!("query=x"))).is_err());
    }
}
