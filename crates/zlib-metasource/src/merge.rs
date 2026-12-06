//! 候选结果合并与评分。对应 Go 版本 `internal/metasource/merge.go`——这是
//! 整个元数据聚合逻辑里密度最高的部分：用并查集把描述同一本书的候选结果
//! 聚成一组，为每组算出合并后的字段，再按与查询的匹配程度打分排序。
//!
//! 核心规则完整保留自 Go 版本，不做简化：
//! - 共享一个 ISBN 的候选结果必属于同一本书。
//! - 没有共享 ISBN 的候选结果，在标题与首位作者一致时可以合并——除非
//!   合并会把两个不同的"版本标识符"（ISBN/豆瓣ID/Goodreads ID/微信读书ID）
//!   混到一起，那样就是两个不同版本，不能合并。
//! - 一个精确的 ISBN 匹配且标题也吻合，是唯一能打满分的情况。

use std::collections::HashMap;

use crate::source::{Candidate, Match, Query};
use crate::text::{author_similarity, fold_text, main_title, person_key, title_similarity};

pub const DEFAULT_MIN_SCORE: f64 = 0.45;
pub const DEFAULT_MAX_RESULTS: usize = 10;
const MAX_MERGED_TAGS: usize = 10;
const MAX_TAG_CHARS: usize = 40;
/// 找到的标题至少要与想要的标题这么相似才算数，无论作者多吻合。
const MIN_TITLE_SIMILARITY: f64 = 0.5;
/// 一个未确认的 ISBN（见 `Query::unconfirmed`）在被提升为"本书确认 ISBN"
/// 之前，需要达到比普通匹配更严格的标题相似度门槛，这样一个续作或邻近
/// 标题就不能把提示误判为本书自己的 ISBN。
const HINT_TITLE_SIMILARITY: f64 = 0.62;

fn noise_tags() -> &'static [&'static str] {
    &[
        "accessible book",
        "protected daisy",
        "in library",
        "lending library",
        "internet archive wishlist",
        "overdrive",
        "large type books",
        "open library staff picks",
    ]
}

/// 分类目录维护性标记、不是真正的主题标签：固定清单，加上语言类主题
/// （"spanish language" 之类）、"translations from…"开头、以及带逗号的
/// 长主题词条（通常是编目词表里的复合主题，不适合当标签展示）。
fn is_noise_tag(k: &str) -> bool {
    noise_tags().contains(&k)
        || k.ends_with(" language")
        || k.starts_with("translations from")
        || k.contains(',')
}

/// 极简并查集：`parent[i]` 是 `i` 所在集合的代表元素。
struct UnionFind {
    parent: Vec<usize>,
}

impl UnionFind {
    fn new(n: usize) -> Self {
        Self {
            parent: (0..n).collect(),
        }
    }

    fn find(&mut self, i: usize) -> usize {
        if self.parent[i] != i {
            self.parent[i] = self.find(self.parent[i]);
        }
        self.parent[i]
    }

    fn union(&mut self, a: usize, b: usize) {
        let (ra, rb) = (self.find(a), self.find(b));
        if ra != rb {
            self.parent[ra] = rb;
        }
    }
}

/// 把共享查找键的候选结果聚合成分组、合并每组字段并打分，返回按分数降序
/// 排列的结果。对应 Go 版本的 `rankAndMerge`。
///
/// 聚合规则：共享一个 ISBN 的候选结果是同一本书；没有共享 ISBN 时，标题
/// 和首位作者一致的候选结果会被聚合，除非这样做会把两个不同的 ISBN（或
/// 其它版本标识符）混到一起。
pub fn rank_and_merge(
    q: &Query,
    candidates: Vec<Candidate>,
    min_score: f64,
    limit: usize,
) -> Vec<Candidate> {
    let n = candidates.len();
    let mut uf = UnionFind::new(n);

    // 第一轮：按 ISBN 聚合。
    let mut by_isbn: HashMap<String, usize> = HashMap::new();
    for (i, c) in candidates.iter().enumerate() {
        if let Some(isbn) = c.isbn() {
            let isbn = isbn.to_string();
            if let Some(&j) = by_isbn.get(&isbn) {
                uf.union(i, j);
            } else {
                by_isbn.insert(isbn, i);
            }
        }
    }

    // 第二轮：按"折叠标题 + 首位作者"键聚合，除非会混淆不同版本标识符。
    let mut by_key: HashMap<String, usize> = HashMap::new();
    for i in 0..n {
        let key = merge_key(&candidates[i]);
        if key.is_empty() {
            continue;
        }
        match by_key.get(&key) {
            None => {
                by_key.insert(key, i);
            }
            Some(&j) => {
                let (ri, rj) = (uf.find(i), uf.find(j));
                // `cannot_join` 需要知道"每个候选最终属于哪个分组"，必须是
                // 对每个下标都调用过 find() 路径压缩后的真实根，而不是
                // parent 数组的原始快照（那样可能是尚未压缩的中间父节点，
                // 会让判断漏掉本该属于同一分组的候选）。
                let roots = full_roots(&mut uf, n);
                if ri != rj && !cannot_join(&candidates, &roots, ri, rj) {
                    uf.union(ri, rj);
                }
            }
        }
    }

    // 按代表元素分组，保持候选结果原始出现顺序。
    let mut pool_order: Vec<usize> = Vec::new();
    let mut pools: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..n {
        let root = uf.find(i);
        if !pools.contains_key(&root) {
            pool_order.push(root);
        }
        pools.entry(root).or_default().push(i);
    }

    let mut out: Vec<Candidate> = Vec::new();
    for root in &pool_order {
        let indices = &pools[root];
        let pool: Vec<Candidate> = indices.iter().map(|&i| candidates[i].clone()).collect();
        let mut merged = merge_pool(q, &pool);
        let (m, score) = score_candidate(q, &merged);
        merged.r#match = m;
        merged.score = score;
        if merged.r#match == Match::Isbn || merged.score >= min_score {
            out.push(merged);
        }
    }

    out.sort_by(|a, b| compare_candidates(q, a, b));
    if limit > 0 && out.len() > limit {
        out.truncate(limit);
    }
    out
}

/// 对每个下标 `0..n` 都调用一次 `find()`（完整路径压缩），返回每个元素
/// 当前真正所属的根。
///
/// 这与直接读 `parent` 数组快照不是一回事：`parent[i]` 在路径压缩完成前
/// 可能是一个中间父节点而不是最终根，用那种半压缩的快照去判断"`i` 是否
/// 属于 `root` 这个分组"会漏判——这是本文件曾经出现过的一个真实 bug
/// （见 `rank_and_merge` 调用处的说明），这个函数的存在就是为了确保
/// `cannot_join` 永远拿到完全压缩后的根。
fn full_roots(uf: &mut UnionFind, n: usize) -> Vec<usize> {
    (0..n).map(|i| uf.find(i)).collect()
}

/// 聚合键："折叠后的主标题"，如果有作者则再拼上首位作者的规范化键。
fn merge_key(c: &Candidate) -> String {
    let mut key: String = fold_text(&main_title(&c.title)).into_iter().collect();
    if key.is_empty() {
        return String::new();
    }
    if let Some(first_author) = c.authors.first() {
        key.push('|');
        key.push_str(&person_key(first_author));
    }
    key
}

/// 返回分组 `root` 里出现过的版本标识符（按 scheme 取第一个非空值）：
/// ISBN、豆瓣、Goodreads 或微信读书的书籍 ID。两个分组如果在同一个 scheme
/// 上持有不同的值，就不能合并；分组之间没有共同 scheme 时谁都不能反驳谁。
fn editions_of(candidates: &[Candidate], roots: &[usize], root: usize) -> HashMap<String, String> {
    let schemes = ["isbn", "goodreads", "douban", "weread"];
    let mut out = HashMap::new();
    for (i, c) in candidates.iter().enumerate() {
        if roots[i] != root {
            continue;
        }
        for id in &c.identifiers {
            if schemes.contains(&id.scheme.as_str())
                && !id.value.is_empty()
                && !out.contains_key(&id.scheme)
            {
                out.insert(id.scheme.clone(), id.value.clone());
            }
        }
    }
    out
}

fn edition_level(candidates: &[Candidate], roots: &[usize], root: usize) -> bool {
    candidates
        .iter()
        .enumerate()
        .any(|(i, c)| roots[i] == root && c.edition_level)
}

/// 两个分组是否必须保持分离：它们在某个版本标识符 scheme 上持有不同的
/// 值，或者两者都描述了具体版本但没有任何共同 scheme 可以互相印证
/// （这时谁也不能证明两者是同一本书）。只描述"作品级"结果的分组可以
/// 加入任意一边。
fn cannot_join(candidates: &[Candidate], roots: &[usize], ra: usize, rb: usize) -> bool {
    let a = editions_of(candidates, roots, ra);
    let b = editions_of(candidates, roots, rb);
    let mut shared = false;
    for (scheme, v) in &a {
        if let Some(w) = b.get(scheme) {
            if w != v {
                return true;
            }
            shared = true;
        }
    }
    !shared
        && edition_level(candidates, roots, ra)
        && edition_level(candidates, roots, rb)
        && (!a.is_empty() || !b.is_empty())
}

/// 把 `c` 与查询 `q` 关联起来评分。共享 ISBN 且标题吻合是唯一能打满分
/// （1.0）的情况（一个"未确认"的 ISBN 还需要标题不是来自同一条记录的
/// 猜测）。标题与 ISBN 共享但标题不符时打 0.5 分（文件常常携带另一本书
/// 的 ISBN，结果仍保留但被标记）。否则由标题（65%）和作者（35%）决定，
/// 每多一个来源佐证加一点小奖励。
pub fn score_candidate(q: &Query, c: &Candidate) -> (Match, f64) {
    if let Some(isbn) = c.isbn() {
        if q.isbns.iter().any(|v| v == isbn) {
            let unconfirmed = q.unconfirmed.iter().any(|v| v == isbn);
            let need = if unconfirmed {
                HINT_TITLE_SIMILARITY
            } else {
                MIN_TITLE_SIMILARITY
            };
            if !q.title.is_empty() && title_similarity(&q.title, &c.title) < need {
                return (Match::Isbn, 0.5);
            }
            // 来自文件名/下载记录猜测的标题，和下载记录自带的 ISBN 同出
            // 一条记录，不能互相佐证；标题缺失时更是无从佐证。
            if unconfirmed && (q.title_guessed || q.title.is_empty()) {
                return (Match::Isbn, 0.5);
            }
            return (Match::Isbn, 1.0);
        }
    }
    let ts = title_similarity(&q.title, &c.title);
    if ts < MIN_TITLE_SIMILARITY {
        return (Match::Title, ts * 0.5);
    }
    let mut s = ts;
    if !q.authors.is_empty() {
        s = 0.65 * ts + 0.35 * author_similarity(&q.authors, &c.authors);
    }
    s += (0.03 * (c.sources.len().saturating_sub(1)) as f64).min(0.06);
    s += edition_bonus(q, c);
    (Match::Title, s.min(0.99))
}

/// 出版社或出版年份一致时给标题匹配加的小奖励，让一本书的多个版本里，
/// 与文件本身信息一致的那个排在前面。远低于 ISBN 带来的分数差，且不
/// 适用于 ISBN 匹配（那条路径已经是满分或被标记的 0.5 分）。
fn edition_bonus(q: &Query, c: &Candidate) -> f64 {
    let mut bonus = 0.0;
    let p: String = fold_text(&q.publisher).into_iter().collect();
    let cp: String = fold_text(&c.publisher).into_iter().collect();
    if p.chars().count() >= 2
        && cp.chars().count() >= 2
        && (p == cp || p.contains(&cp) || cp.contains(&p))
    {
        bonus += 0.04;
    }
    if q.year.len() == 4 && c.published.starts_with(&q.year) {
        bonus += 0.03;
    }
    bonus
}

fn completeness(c: &Candidate) -> i32 {
    [
        !c.title.is_empty(),
        !c.authors.is_empty(),
        !c.publisher.is_empty(),
        !c.languages.is_empty(),
        !c.tags.is_empty(),
        !c.published.is_empty(),
        !c.description.is_empty(),
        c.isbn().is_some(),
        !c.cover_url.is_empty(),
    ]
    .iter()
    .filter(|&&v| v)
    .count() as i32
}

/// 候选结果排序比较器：ISBN 匹配优先于标题匹配，然后按分数降序、按版本
/// 一致奖励、按来源数量、按字段完整度、最后按标题文本做稳定的兜底排序。
fn compare_candidates(q: &Query, a: &Candidate, b: &Candidate) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let a_isbn = a.r#match == Match::Isbn;
    let b_isbn = b.r#match == Match::Isbn;
    if a_isbn != b_isbn {
        return if a_isbn {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    b.score
        .partial_cmp(&a.score)
        .unwrap_or(Ordering::Equal)
        .then_with(|| {
            edition_bonus(q, b)
                .partial_cmp(&edition_bonus(q, a))
                .unwrap_or(Ordering::Equal)
        })
        .then_with(|| b.sources.len().cmp(&a.sources.len()))
        .then_with(|| completeness(b).cmp(&completeness(a)))
        .then_with(|| a.title.cmp(&b.title))
}

/// 把描述同一本书的候选结果合并成一个。每个字段有自己的合并规则（见各
/// 字段对应的子函数），对应 Go 版本的 `mergePool`。
fn merge_pool(q: &Query, pool: &[Candidate]) -> Candidate {
    let mut out = Candidate::default();
    let mut names: Vec<String> = Vec::new();
    for c in pool {
        for n in &c.sources {
            if !names.contains(n) {
                names.push(n.clone());
            }
        }
        out.edition_level = out.edition_level || c.edition_level;
    }
    names.sort();
    out.sources = names;

    out.title = pick_best(
        pool.iter().map(|c| c.title.clone()),
        |s| fold_text(&s).into_iter().collect::<String>(),
        |a, b| {
            if !q.title.is_empty() {
                let (sa, sb) = (title_similarity(&q.title, a), title_similarity(&q.title, b));
                if sa != sb {
                    return sa > sb;
                }
            }
            shorter(a, b)
        },
    )
    .unwrap_or_default();

    if let Some(authors) = pick_author_list(pool) {
        out.authors = authors;
    }

    out.publisher = pick_best(
        pool.iter().map(|c| c.publisher.clone()),
        |s| fold_text(&s).into_iter().collect::<String>(),
        shorter,
    )
    .unwrap_or_default();

    if let Some(lang) = pick_best(
        pool.iter().filter_map(|c| c.languages.first().cloned()),
        |s| s.to_lowercase(),
        shorter,
    ) {
        out.languages = vec![lang];
    }

    out.published = pick_best_date(pool);

    for c in pool {
        if c.description.chars().count() > out.description.chars().count() {
            out.description = c.description.clone();
        }
    }

    // 丛书名：第一个给出丛书名的来源胜出（沿用它的拼写）；另一个来源
    // 给出同一个丛书名且带位置时，若当前还没有位置就补上。
    for c in pool {
        if c.series.is_empty() {
            continue;
        }
        if out.series.is_empty() {
            out.series = c.series.clone();
            out.series_index = c.series_index;
        } else if fold_text(&c.series) == fold_text(&out.series) && out.series_index == 0.0 {
            out.series_index = c.series_index;
        }
    }

    out.tags = merge_tags(pool);
    out.identifiers = merge_identifiers(q, pool);

    let mut best_rank = i32::MAX;
    for c in pool {
        if !c.cover_url.is_empty() && c.cover_rank < best_rank {
            out.cover_url = c.cover_url.clone();
            out.cover_rank = c.cover_rank;
            best_rank = c.cover_rank;
        }
    }

    out
}

fn shorter(a: &str, b: &str) -> bool {
    a.len() < b.len() || (a.len() == b.len() && a < b)
}

/// 在一组候选值里，按"折叠键相同的最多票数"选出最常见的一个；票数相同
/// 时用 `better` 决胜（`better(a, b)` 为真表示 `a` 应该胜过 `b`）。
fn pick_best(
    values: impl Iterator<Item = String>,
    key: impl Fn(String) -> String,
    better: impl Fn(&str, &str) -> bool,
) -> Option<String> {
    let mut counts: HashMap<String, i32> = HashMap::new();
    let mut first: HashMap<String, String> = HashMap::new();
    for v in values {
        if v.is_empty() {
            continue;
        }
        let k = key(v.clone());
        *counts.entry(k.clone()).or_insert(0) += 1;
        first.entry(k).or_insert(v);
    }
    let mut best: Option<String> = None;
    let mut best_n = 0;
    for (k, n) in &counts {
        let v = &first[k];
        let take = match &best {
            None => true,
            Some(b) => *n > best_n || (*n == best_n && better(v, b)),
        };
        if take {
            best = Some(v.clone());
            best_n = *n;
        }
    }
    best
}

fn pick_author_list(pool: &[Candidate]) -> Option<Vec<String>> {
    let mut counts: HashMap<String, i32> = HashMap::new();
    let mut lists: HashMap<String, Vec<String>> = HashMap::new();
    for c in pool {
        if c.authors.is_empty() {
            continue;
        }
        let key = c
            .authors
            .iter()
            .map(|a| person_key(a))
            .collect::<Vec<_>>()
            .join("|");
        *counts.entry(key.clone()).or_insert(0) += 1;
        lists.entry(key).or_insert_with(|| c.authors.clone());
    }
    let mut best_key: Option<String> = None;
    let mut best_n = 0;
    for (k, n) in &counts {
        let take = match &best_key {
            None => true,
            Some(b) => {
                let (la, lb) = (lists[k].len(), lists[b].len());
                *n > best_n || (*n == best_n && (la > lb || (la == lb && k < b)))
            }
        };
        if take {
            best_key = Some(k.clone());
            best_n = *n;
        }
    }
    best_key.map(|k| lists[&k].clone())
}

/// 合并出版日期：按年份票数最多的胜出，年份票数相同时精度更高的胜出
/// （再相同取较早的日期）；选定年份后，在该年份下取精度最高的具体日期。
fn pick_best_date(pool: &[Candidate]) -> String {
    let dates: Vec<String> = pool.iter().map(|c| c.published.clone()).collect();
    let best_year = pick_best(
        dates.iter().cloned(),
        |s| s.chars().take(4).collect(),
        |a, b| {
            if a.len() != b.len() {
                a.len() > b.len()
            } else {
                a < b
            }
        },
    );
    let Some(mut best) = best_year else {
        return String::new();
    };
    let year = best.chars().take(4).collect::<String>();
    for d in &dates {
        if d.starts_with(&year) && (d.len() > best.len() || (d.len() == best.len() && *d < best)) {
            best = d.clone();
        }
    }
    best
}

fn merge_tags(pool: &[Candidate]) -> Vec<String> {
    let mut counts: HashMap<String, i32> = HashMap::new();
    let mut display: HashMap<String, String> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for c in pool {
        for t in &c.tags {
            let k = t.to_lowercase();
            if is_noise_tag(&k) || t.chars().count() > MAX_TAG_CHARS {
                continue;
            }
            if !display.contains_key(&k) {
                display.insert(k.clone(), t.clone());
                order.push(k.clone());
            }
            *counts.entry(k).or_insert(0) += 1;
        }
    }
    order.sort_by(|a, b| counts[b].cmp(&counts[a]));
    order.truncate(MAX_MERGED_TAGS);
    order.into_iter().map(|k| display[&k].clone()).collect()
}

fn merge_identifiers(q: &Query, pool: &[Candidate]) -> Vec<crate::source::Identifier> {
    use crate::source::Identifier;

    let mut isbn_counts: HashMap<String, i32> = HashMap::new();
    for c in pool {
        if let Some(v) = c.isbn() {
            *isbn_counts.entry(v.to_string()).or_insert(0) += 1;
        }
    }
    let mut candidates: Vec<String> = isbn_counts.keys().cloned().collect();
    // 查询指定的 ISBN 优先；然后按出现次数多的优先；再按字典序兜底，
    // 保证结果不依赖 HashMap 的迭代顺序。
    candidates.sort_by(|a, b| {
        let qa = q.isbns.iter().any(|v| v == a);
        let qb = q.isbns.iter().any(|v| v == b);
        qb.cmp(&qa)
            .then_with(|| isbn_counts[b].cmp(&isbn_counts[a]))
            .then_with(|| a.cmp(b))
    });

    let mut out = Vec::new();
    let mut seen_schemes: Vec<String> = Vec::new();
    if let Some(best) = candidates.first() {
        out.push(Identifier {
            scheme: "isbn".to_string(),
            value: best.clone(),
        });
        seen_schemes.push("isbn".to_string());
    }
    for c in pool {
        for id in &c.identifiers {
            if !seen_schemes.contains(&id.scheme) {
                seen_schemes.push(id.scheme.clone());
                out.push(id.clone());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Identifier;

    fn candidate(title: &str, isbn: Option<&str>, sources: &[&str]) -> Candidate {
        let mut c = Candidate {
            title: title.to_string(),
            sources: sources.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };
        if let Some(isbn) = isbn {
            c.identifiers.push(Identifier {
                scheme: "isbn".to_string(),
                value: isbn.to_string(),
            });
            c.edition_level = true;
        }
        c
    }

    #[test]
    fn candidates_sharing_isbn_are_merged_into_one() {
        let q = Query {
            title: "Dune".to_string(),
            isbns: vec!["9780441013593".to_string()],
            ..Default::default()
        };
        let candidates = vec![
            candidate("Dune", Some("9780441013593"), &["Open Library"]),
            candidate(
                "Dune (Mass Market)",
                Some("9780441013593"),
                &["Google Books"],
            ),
        ];
        let merged = rank_and_merge(&q, candidates, DEFAULT_MIN_SCORE, DEFAULT_MAX_RESULTS);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].r#match, Match::Isbn);
        assert_eq!(merged[0].score, 1.0);
    }

    #[test]
    fn candidates_with_different_isbns_are_not_merged() {
        let q = Query {
            title: "Dune".to_string(),
            ..Default::default()
        };
        let candidates = vec![
            candidate("Dune", Some("9780441013593"), &["A"]),
            candidate("Dune", Some("9780593099322"), &["B"]),
        ];
        let merged = rank_and_merge(&q, candidates, 0.0, DEFAULT_MAX_RESULTS);
        assert_eq!(merged.len(), 2, "two different editions must stay separate");
    }

    #[test]
    fn low_similarity_title_only_match_is_dropped_below_min_score() {
        let q = Query {
            title: "Dune".to_string(),
            ..Default::default()
        };
        let candidates = vec![candidate("Totally Unrelated Book Title", None, &["A"])];
        let merged = rank_and_merge(&q, candidates, DEFAULT_MIN_SCORE, DEFAULT_MAX_RESULTS);
        assert!(
            merged.is_empty(),
            "a poor title match below min_score should be dropped"
        );
    }

    #[test]
    fn isbn_match_with_disagreeing_title_scores_half() {
        let q = Query {
            title: "Dune".to_string(),
            isbns: vec!["9780441013593".to_string()],
            ..Default::default()
        };
        let c = candidate("Completely Different Book", Some("9780441013593"), &["A"]);
        let (m, score) = score_candidate(&q, &c);
        assert_eq!(m, Match::Isbn);
        assert_eq!(score, 0.5);
    }

    #[test]
    fn result_limit_truncates_output() {
        let q = Query {
            title: "Dune".to_string(),
            ..Default::default()
        };
        let candidates = vec![
            candidate("Dune", None, &["A"]),
            candidate("Dune Messiah", None, &["B"]),
            candidate("Children of Dune", None, &["C"]),
        ];
        let merged = rank_and_merge(&q, candidates, 0.0, 2);
        assert_eq!(merged.len(), 2);
    }

    #[test]
    fn merge_tags_drops_noise_and_caps_count() {
        let mut c1 = candidate("Dune", None, &["A"]);
        c1.tags = vec!["Science Fiction".to_string(), "Accessible Book".to_string()];
        let mut c2 = candidate("Dune", None, &["B"]);
        c2.tags = vec!["Science Fiction".to_string(), "Adventure".to_string()];
        let merged = merge_tags(&[c1, c2]);
        assert!(merged.contains(&"Science Fiction".to_string()));
        assert!(
            !merged
                .iter()
                .any(|t| t.eq_ignore_ascii_case("accessible book"))
        );
    }

    /// 基本的多候选合并健全性测试：一本书的三个来源（共享 ISBN 的两个 +
    /// 标题作者一致但没有 ISBN 的一个）应该合并成一个结果。
    #[test]
    fn three_sources_of_the_same_book_merge_into_one() {
        let q = Query {
            title: "Dune".to_string(),
            isbns: vec!["9780441013593".to_string()],
            ..Default::default()
        };
        let mut a = candidate("Dune", Some("9780441013593"), &["Open Library"]);
        a.authors = vec!["Frank Herbert".to_string()];
        let mut b = candidate("Dune", Some("9780441013593"), &["Google Books"]);
        b.authors = vec!["Frank Herbert".to_string()];
        let mut c = candidate("Dune", None, &["Goodreads"]);
        c.authors = vec!["Frank Herbert".to_string()];
        let merged = rank_and_merge(&q, vec![a, b, c], 0.0, DEFAULT_MAX_RESULTS);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].sources.len(), 3);
    }

    /// 回归测试：这是一个真正被发现过的 bug，不是臆想的边界情况——曾经的
    /// 实现在判断"两个分组能否合并"时，用了并查集 parent 数组的原始快照
    /// 而不是完全路径压缩后的根。经随机化搜索验证（对数万个随机候选组合
    /// 跑两种实现对比），这个具体场景会让快照版本把两本持有不同 ISBN 的
    /// 书错误地合并成一个结果——这比"漏并"更严重：它会把两本不同书的
    /// 元数据混在一起写回文件。
    ///
    /// 触发条件：两本不同的书各自有一个"无 ISBN"的候选和一个"有 ISBN"的
    /// 候选，且两本书所用的 ISBN 在按标题键分组时与另一本书的 ISBN
    /// 发生交叉引用——具体结构见下面每个候选的注释。这个数据集和处理
    /// 顺序不是随意选的：是从数万次随机模拟里筛出来的、确实会让两种
    /// 实现给出不同分组的最小复现。
    #[test]
    fn cross_referenced_isbns_across_title_keys_do_not_merge_different_books() {
        let q = Query::default();
        let candidates = vec![
            // 0: "K0" 标题键，没有 ISBN。
            candidate("K0", None, &[]),
            // 1: "K0" 标题键，ISBN1——会在第一轮按 ISBN 与候选 3 聚合。
            candidate("K0", Some("9780441013593"), &["Src1"]),
            // 2: "K1" 标题键，没有 ISBN。
            candidate("K1", None, &[]),
            // 3: "K1" 标题键，ISBN1——与候选 1 共享 ISBN1，但标题键不同。
            candidate("K1", Some("9780441013593"), &["Src3"]),
            // 4: "K1" 标题键，ISBN0——会在第一轮按 ISBN 与候选 5 聚合。
            candidate("K1", Some("9780593099322"), &["Src4"]),
            // 5: "K0" 标题键，ISBN0——与候选 4 共享 ISBN0，但标题键不同。
            candidate("K0", Some("9780593099322"), &["Src5"]),
        ];
        let merged = rank_and_merge(&q, candidates, 0.0, DEFAULT_MAX_RESULTS);
        assert_eq!(
            merged.len(),
            2,
            "ISBN1 (K0/K1 cross-reference) and ISBN0 (K1/K0 cross-reference) describe two \
             different books and must never be merged into one result, even though both \
             title keys (K0, K1) appear on both sides"
        );
        let all_isbns: std::collections::HashSet<&str> =
            merged.iter().filter_map(|c| c.isbn()).collect();
        assert_eq!(
            all_isbns.len(),
            2,
            "the two merged results must keep their own distinct ISBN, not share one"
        );
    }
}
