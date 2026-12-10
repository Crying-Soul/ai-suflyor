//! Retrieval over the call's documents («досье + поиск»): a file is chunked by its markdown
//! headings and searched with BM25 per question. The corpus is small (a handful of files), so
//! the index lives in memory and is rebuilt whenever the context is assembled; nothing persists.

use std::collections::HashMap;

/// Rough tokens: Cyrillic runs ~2.5-3 characters a token, Latin ~4. Errs high.
pub fn tokens(s: &str) -> u64 {
    (s.chars().count() as u64).div_ceil(3)
}

/// One piece of a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    /// The node the file came from: "profile", "company" or "call".
    pub source: String,
    pub name: String,
    /// Heading path like "Опыт > Проекты"; empty for text before the first heading.
    pub section: String,
    pub text: String,
}

/// A chunk holds at most this many tokens; a longer section splits at line breaks. A single line
/// longer than this stays whole: no mid-line cuts.
const MAX_TOKENS: u64 = 250;

/// How many chunks go into one turn.
pub const TOP_K: usize = 6;
/// A turn carries at most this many tokens of excerpts: the system path is budgeted
/// (`DOC_TOKENS`), the turn path must not smuggle in a file-sized block.
const TURN_TOKENS: u64 = 3_000;

/// Splits a document into chunks: one per ATX heading section (`#`), a longer section at line
/// breaks. A `#` line inside a code fence is text, not a heading; an empty section is dropped.
pub fn chunk(source: &str, name: &str, text: &str) -> Vec<Chunk> {
    let mut out = Vec::new();
    for (section, body) in sections(text) {
        let body = body.trim();
        if body.is_empty() {
            continue;
        }
        let pieces = if tokens(body) <= MAX_TOKENS { vec![body.to_string()] } else { split_lines(body, MAX_TOKENS) };
        for text in pieces {
            out.push(Chunk { source: source.into(), name: name.into(), section: section.clone(), text });
        }
    }
    out
}

/// Sections of `text`: (heading path, body). Text before the first heading has an empty path.
fn sections(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut path: Vec<(usize, String)> = Vec::new();
    let mut section = String::new();
    let mut body = String::new();
    let mut fence = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            fence = !fence;
            body.push_str(line);
            body.push('\n');
            continue;
        }
        let hashes = trimmed.chars().take_while(|&c| c == '#').count();
        let rest = &trimmed[hashes..];
        if !fence && (1..=6).contains(&hashes) && (rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t')) {
            if !section.is_empty() || !body.is_empty() {
                out.push((std::mem::take(&mut section), std::mem::take(&mut body)));
            }
            path.retain(|(l, _)| *l < hashes);
            path.push((hashes, rest.trim().to_string()));
            section = path.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>().join(" > ");
            continue;
        }
        body.push_str(line);
        body.push('\n');
    }
    out.push((section, body));
    out
}

/// Splits `s` into pieces of at most `max` tokens at line breaks.
fn split_lines(s: &str, max: u64) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    for line in s.lines() {
        if !cur.is_empty() && tokens(&cur) + tokens(line) + 1 > max {
            out.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push('\n');
        }
        cur.push_str(line);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Lowercase letter/digit runs; `is_alphanumeric` covers Cyrillic.
fn words(s: &str) -> impl Iterator<Item = String> + use<'_> {
    s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase)
}

/// BM25 (k1 = 1.2, b = 0.75) over the chunks. A query whose words are all absent from the corpus
/// returns nothing: retrieval only narrows the corpus, it never invents matches.
#[derive(Default)]
pub struct Index {
    chunks: Vec<Chunk>,
    /// word -> (chunk, its term frequency in that chunk).
    postings: HashMap<Box<str>, Vec<(u32, u32)>>,
    /// Indexed words of each chunk (its `section` plus its text).
    lengths: Vec<u32>,
    avgdl: f64,
}

impl Index {
    pub fn build(chunks: Vec<Chunk>) -> Index {
        let mut postings: HashMap<Box<str>, Vec<(u32, u32)>> = HashMap::new();
        let mut lengths = Vec::with_capacity(chunks.len());
        for (i, c) in chunks.iter().enumerate() {
            let mut tf: HashMap<String, u32> = HashMap::new();
            let mut len = 0u32;
            for w in words(&c.section).chain(words(&c.text)) {
                *tf.entry(w).or_default() += 1;
                len += 1;
            }
            for (w, n) in tf {
                postings.entry(w.into_boxed_str()).or_default().push((i as u32, n));
            }
            lengths.push(len);
        }
        let avgdl = lengths.iter().sum::<u32>() as f64 / lengths.len().max(1) as f64;
        Index { chunks, postings, lengths, avgdl }
    }

    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    /// The `k` best chunks for `query`, best first; empty when nothing matches.
    pub fn search(&self, query: &str, k: usize) -> Vec<&Chunk> {
        let mut scores: HashMap<u32, f64> = HashMap::new();
        for w in words(query) {
            let Some(ps) = self.postings.get(w.as_str()) else { continue };
            let n = ps.len() as f64;
            let idf = (1.0 + (self.chunks.len() as f64 - n + 0.5) / (n + 0.5)).ln();
            for &(doc, tf) in ps {
                let dl = self.lengths[doc as usize] as f64;
                let tf_norm = tf as f64 * 2.2 / (tf as f64 + 1.2 * (1.0 - 0.75 + 0.75 * dl / self.avgdl));
                *scores.entry(doc).or_default() += idf * tf_norm;
            }
        }
        let mut ranked: Vec<(u32, f64)> = scores.into_iter().collect();
        // Ties by index: the same question must pick the same chunks on every run.
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        ranked.truncate(k);
        ranked.into_iter().map(|(i, _)| &self.chunks[i as usize]).collect()
    }

    /// The `k` best chunks for `query`, rendered for a turn; empty for no match. Chunks that
    /// do not fit the turn budget are skipped: the budget is spent on the next ones in rank.
    pub fn retrieve(&self, query: &str, k: usize) -> String {
        let mut s = String::new();
        let mut used = 0;
        for c in self.search(query, k) {
            let t = tokens(&c.text);
            if used + t > TURN_TOKENS {
                continue;
            }
            used += t;
            s.push_str(&render(std::slice::from_ref(&c)));
        }
        s
    }

    /// Best-`k` excerpts for `query`; when nothing matched and `wide` differs from it, retry with `wide`.
    /// The retrieval is history-expanded first and widened only on a miss: the wide query must not
    /// drag the ranking toward the history when the question itself matches the corpus.
    pub fn retrieve_with(&self, query: &str, wide: Option<&str>, k: usize) -> String {
        let s = self.retrieve(query, k);
        if !s.is_empty() || wide.is_none_or(|w| w == query) {
            return s;
        }
        self.retrieve(wide.unwrap(), k)
    }
}

/// Chunks as they enter a turn: one `<document>` per chunk inside `<context>`.
pub fn render(chunks: &[&Chunk]) -> String {
    if chunks.is_empty() {
        return String::new();
    }
    let mut s = String::from("<context>\n");
    for c in chunks {
        let section = if c.section.is_empty() { String::new() } else { format!(" section=\"{}\"", attr(&c.section)) };
        s.push_str(&format!("<document source=\"{}\" name=\"{}\"{section}>\n{}\n</document>\n", attr(&c.source), attr(&c.name), c.text));
    }
    s.push_str("</context>\n");
    s
}

fn attr(s: &str) -> String {
    s.replace('"', "'").replace('<', "‹").replace('>', "›").replace('\n', " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_errs_high_like_the_context_budget() {
        assert_eq!(tokens(""), 0);
        assert_eq!(tokens("слово"), 2);
        assert_eq!(tokens("abcd"), 2);
    }

    #[test]
    fn sections_carry_the_heading_path() {
        let (s, b) = &sections("# Опыт\nтекст\n## Проекты\nподробно")[0];
        assert_eq!(s, "Опыт");
        assert_eq!(b, "текст\n");
        let (s, b) = &sections("# Опыт\nтекст\n## Проекты\nподробно")[1];
        assert_eq!(s, "Опыт > Проекты");
        assert_eq!(b, "подробно\n");
        let (s, b) = &sections("до заголовка\n# А\n")[0];
        assert_eq!((s.as_str(), b.as_str()), ("", "до заголовка\n"));
    }

    #[test]
    fn heading_needs_a_space_and_fences_are_text() {
        assert_eq!(sections("#tag\nx").len(), 1, "`#tag` is not a heading");
        assert_eq!(sections("####### семь\nx").len(), 1, "seven hashes are not a heading");
        let fenced = sections("```\n# не заголовок\n```\n# Заголовок\nтело");
        assert_eq!(fenced.len(), 2, "a `#` line inside a fence is text");
        assert_eq!(fenced[0].1, "```\n# не заголовок\n```\n");
        assert_eq!(fenced[1].0, "Заголовок");
    }

    #[test]
    fn a_longer_section_splits_at_line_breaks() {
        let line = "слово ".repeat(120); // ~720 chars, ~240 tokens
        let text = format!("# А\n{line}\n{line}\n{line}\n{line}\n{line}");
        let chunks = chunk("profile", "cv.md", &text);
        assert!(chunks.len() >= 2, "over {MAX_TOKENS} tokens: split");
        assert!(chunks.iter().all(|c| tokens(&c.text) <= MAX_TOKENS + 200), "one long line may stick out");
        let joined = chunks.iter().map(|c| c.text.as_str()).collect::<Vec<_>>().join("\n");
        assert_eq!(joined.replace('\n', " "), text.split_once('\n').unwrap().1.trim().replace('\n', " "), "no words lost");
        assert!(chunks.iter().all(|c| c.section == "А" && c.name == "cv.md" && c.source == "profile"));
    }

    #[test]
    fn headings_and_empty_bodies_make_no_chunks() {
        assert!(chunk("p", "f.md", "# А\n## Б\n\nтекст").len() == 1, "an empty section is dropped, Б stays");
        assert_eq!(chunk("p", "f.md", "").len(), 0);
        assert_eq!(chunk("p", "f.md", "одна строка").len(), 1);
    }

    fn index() -> Index {
        let docs = [
            ("# Kafka\nПартиции: ключ хешуется в партицию, порядок гарантируется внутри партиции.", "stack.md"),
            ("# Go\nГорутина: лёгкий поток, стек от 2 КБ, планировщик GMP.", "go.md"),
        ];
        Index::build(docs.iter().flat_map(|(t, n)| chunk("company", n, t)).collect())
    }

    #[test]
    fn search_ranks_the_relevant_chunk_first() {
        let ix = index();
        let hits = ix.search("Как хешуется ключ в партицию kafka?", 2);
        assert_eq!(hits[0].name, "stack.md");
        assert!(hits.len() <= 2);
    }

    #[test]
    fn no_overlap_means_no_results() {
        let ix = index();
        assert!(ix.search("xyzzy плоскость", 3).is_empty(), "a word absent from the corpus matches nothing");
        assert!(ix.search("", 3).is_empty());
        assert!(!ix.is_empty());
        assert!(Index::default().search("kafka", 3).is_empty());
    }

    #[test]
    fn the_query_is_case_insensitive_and_counts_top_k() {
        let mut chunks = [chunk("p", "a.md", "зарплата вилка 300"), chunk("p", "b.md", "зарплата и условия")].concat();
        for i in 0..8 {
            chunks.extend(chunk("p", &format!("f{i}.md"), "Зарплата обсуждается на финале."));
        }
        let ix = Index::build(chunks);
        let hits = ix.search("ЗАРПЛАТА", 3);
        assert_eq!(hits.len(), 3, "k truncates");
        assert!(hits.iter().all(|c| c.text.to_lowercase().contains("зарплата")), "case-insensitive");
    }

    #[test]
    fn a_word_in_every_chunk_still_ranks() {
        let ix = index();
        let hits = ix.search("горутина партиции", 2);
        assert_eq!(hits.len(), 2, "both chunks match, BM25 ranks them: {}", hits[0].name);
    }

    #[test]
    fn render_escapes_and_wraps() {
        assert_eq!(render(&[]), "");
        let c = Chunk { source: "company".into(), name: "va\"ncy.md".into(), section: "О".into(), text: "тело".into() };
        let r = render(&[&c]);
        assert!(r.starts_with("<context>\n") && r.ends_with("</context>\n"), "{r}");
        assert!(r.contains(r#"<document source="company" name="va'ncy.md" section="О">"#), "{r}");
        let plain = Chunk { source: "p".into(), name: "n".into(), section: String::new(), text: "т".into() };
        assert!(render(&[&plain]).contains(r#"name="n">"#), "no empty section attr");
        let ix = index();
        assert_eq!(ix.retrieve("горутина", 1), render(&ix.search("горутина", 1)));
        assert_eq!(ix.retrieve("xyzzy", 1), "");
        let angle = Chunk { source: "c".into(), name: "a<b>c\n.md".into(), section: "с".into(), text: "т".into() };
        assert!(render(&[&angle]).contains(r#"name="a‹b›c .md""#), "<, > and \\n stay out of attribute values");
    }

    #[test]
    fn a_turn_carries_a_bounded_amount_of_context() {
        let huge = format!("# Kafka\n{}", "партиции ".repeat(4000)); // one line: one chunk over the budget, best rank
        let normal = "# Kafka\nПартиции: ключ хешуется в партицию.";
        let ix = Index::build([huge.as_str(), normal].iter().flat_map(|t| chunk("c", "f.md", t)).collect());
        assert_eq!(ix.search("партиции", 2)[0].name, "f.md", "the huge chunk ranks first");
        let r = ix.retrieve("партиции", 4);
        assert!(r.contains("хешуется"), "an over-budget chunk is skipped, the fitting one goes in: {r}");
        assert!(tokens(&r) <= TURN_TOKENS, "{:?}", tokens(&r));
    }

    #[test]
    fn retrieve_with_retries_empty_results_with_the_wide_query() {
        let ix = index();
        // The question misses, the wide query (question + history) hits.
        assert_eq!(ix.retrieve_with("xyzzy", Some("xyzzy горутина"), 1), ix.retrieve("горутина", 1));
        // The question hits: the wide query is not used, even if it would match more.
        assert_eq!(ix.retrieve_with("горутина", Some("горутина партиции"), 1), ix.retrieve("горутина", 1));
        // wide identical to query: no pointless second pass.
        assert_eq!(ix.retrieve_with("xyzzy", Some("xyzzy"), 1), "");
        // wide None: plain retrieve.
        assert_eq!(ix.retrieve_with("xyzzy", None, 1), "");
    }

    #[test]
    fn equal_scores_rank_stably() {
        let text = "# А\nодинаковое слово везде.";
        let ix = Index::build((0..8).flat_map(|i| chunk("c", &format!("f{i}.md"), text)).collect());
        let first: Vec<String> = ix.search("слово", 8).iter().map(|c| c.name.clone()).collect();
        for _ in 0..20 {
            let again: Vec<String> = ix.search("слово", 8).iter().map(|c| c.name.clone()).collect();
            assert_eq!(again, first, "ties resolve by index, not hash order");
        }
    }
}
