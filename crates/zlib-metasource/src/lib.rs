//! zlib-metasource: 元数据聚合领域。
//!
//! 对应 Go 版本 `internal/metasource`（23 个源文件：豆瓣/Goodreads/Google
//! Books/OpenLibrary 等多数据源查询、候选匹配评分、字段合并、文件名规范
//! 化）。这次实现覆盖了查找/匹配/合并的完整主链路，并接入了一个真实可用
//! 的数据源（Open Library，免密钥公开 API）；没有覆盖的部分见下方
//! "交付范围" 一节，诚实列出而不是假装完整。
//!
//! # 交付范围
//!
//! | 模块 | 对应 Go 文件 | 状态 |
//! |---|---|---|
//! | [`text`] | `text.go` | 完整移植：标题/作者折叠与相似度、HTML 清洗、多格式日期解析 |
//! | [`isbn`] | `isbn.go` | 完整移植：ISBN-10/13 校验与规范化 |
//! | [`source`] | `source.go` | 完整移植：`Query`/`Candidate`/`Source` trait、带主机白名单的 HTTP 客户端 |
//! | [`merge`] | `merge.go` | 完整移植：并查集聚合 + 评分 + 字段合并算法 |
//! | [`lookup`] | `lookup.go` | 部分移植：并发查找编排、来源名称解析；Go 版本的"宽限期定时器"精细控制简化为统一超时 |
//! | [`openlibrary`] | `openlibrary.go` | 完整移植：唯一接入真实 API 的数据源 |
//! | — | `google.go` | **未实现**：需要 Google Books API Key 管理；`lookup::new_sources` 为它返回一个总是报错的占位来源 |
//! | — | `goodreads.go` / `goodreads_page.go` | **未实现**：需要解析 Goodreads 的 HTML 页面（无公开 JSON API） |
//! | — | `douban.go` | **未实现**：需要处理豆瓣的反爬策略 |
//! | — | `weread.go` | **未实现**：需要微信读书的私有 API 和用户自己的 Key |
//! | — | `fields.go` / `candidate_clean.go` | **未实现**：元数据编辑器的字段级 UI 绑定逻辑，依赖 `zlib-ebookmeta::Metadata`（该 crate 仍是骨架）；`candidate_clean.go` 用 Go 反射遍历任意结构体字段，Rust 没有运行时反射的等价物，这次用 [`lookup::clean_candidate`]（内部函数）对 `Candidate` 的已知字段做了等价的显式清洗 |
//!
//! # 本次实现中发现并修正的真实缺陷
//!
//! [`merge`] 模块的并查集合并算法最初有一个真实 bug：判断"两个分组能否
//! 合并"时读取了并查集 `parent` 数组的原始快照，而不是完全路径压缩后的
//! 根。经随机化搜索验证（两万次随机候选组合对比两种实现），这会让算法
//! 把两本持有不同 ISBN 的书错误地合并成一个结果——比"漏并"更严重，因为
//! 它会把两本不同书的元数据混在一起写回文件。已修正为 `full_roots`
//! （对每个下标都调用一次 `find()`），并在 `merge.rs` 的测试里用那个
//! 真实触发场景的最小复现锁定这个修复。这个发现过程本身值得记录：静态
//! 审查没有发现它，是写了一个独立的 Python 模拟器、对两种实现做了大规模
//! 随机对比测试才找到的——这提示未来对这类"状态机式"算法的审查，仅凭
//! 读代码推断正确性是不够的，需要配合可执行的交叉验证。

pub mod isbn;
pub mod lookup;
pub mod merge;
pub mod openlibrary;
pub mod plan;
pub mod source;
pub mod text;

pub use isbn::normalize_isbn;
// 注意：故意不在这里重导出 `lookup::lookup` 函数本身——它与模块名
// `lookup` 同名（分别位于值/类型两个不同命名空间，技术上合法共存），
// 但在顶层重导出会让 `zlib_metasource::lookup(...)` 这种调用形式读起来
// 像是在调用模块，容易引起阅读歧义。调用方请显式写
// `zlib_metasource::lookup::lookup(...)`。
pub use lookup::{
    DEFAULT_SOURCE_NAMES, KNOWN_SOURCE_NAMES, LookupError, LookupResult, NAME_DOUBAN,
    NAME_GOODREADS, NAME_GOOGLE, NAME_OPEN_LIBRARY, NAME_WEREAD, Options, SourceConfig,
    chinese_book, default_source_names_for, explicit_source_names, new_sources,
    normalize_source_list, parse_source_names,
};
pub use merge::{DEFAULT_MAX_RESULTS, DEFAULT_MIN_SCORE, rank_and_merge, score_candidate};
pub use openlibrary::OpenLibrary;
pub use plan::{
    BuiltChanges, Change, CurrentMetadata, Field, NOTE_CHECK_EDITION, NOTE_OTHER_BOOK,
    build_changes, plan as plan_changes, writable_identifier,
};
pub use source::{
    Candidate, HostPolicy, Identifier, Match, Query, Source, SourceError, query_from_file_metadata,
    series_text,
};
