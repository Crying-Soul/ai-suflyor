//! Retrieval over the call's documents («досье + поиск»): a file is chunked by its markdown
//! headings and searched per question. Hybrid retrieval combines BM25 lexical ranking with
//! character n-gram cosine similarity (morphology, typos, STT spellings), fuses both ranked lists
//! with reciprocal rank fusion, and reranks the fused candidates with coverage and phrase features.
//! The corpus is small (a handful of files), so the index lives in memory and is rebuilt whenever
//! the context is assembled; nothing persists.

use std::collections::{HashMap, HashSet};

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
pub const TOP_K: usize = 10;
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

/// Lowercase letter/digit runs, ё folded to е; `is_alphanumeric` covers Cyrillic.
fn words(s: &str) -> impl Iterator<Item = String> + use<'_> {
    s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(|w| w.to_lowercase().replace('ё', "е"))
}

/// Retrieval stem: trailing vowels and soft signs stripped, then a length cap, so Russian
/// inflection folds together («платежа», «платёж» → «платеж»; «возврата», «возвраты»,
/// «возврат» → «возврат») while unrelated words stay apart («процент», «процесс», «процедура»
/// → «процен», «процес», «процеду»). Latin drops a plural s and caps a letter longer.
fn stem(w: &str) -> String {
    let mut s = if w.is_ascii() && w.len() > 4 && w.ends_with('s') { w[..w.len() - 1].to_string() } else { w.to_string() };
    if w.is_ascii() {
        if s.chars().count() > 7 {
            s = s.chars().take(7).collect();
        }
        return s;
    }
    while s.chars().count() > 3 && s.ends_with(['а', 'е', 'и', 'о', 'у', 'ы', 'э', 'ю', 'я', 'й', 'ь', 'ъ']) {
        s.pop();
    }
    if s.chars().count() > 6 {
        s = s.chars().take(6).collect();
    }
    s
}

/// Tokens that carry no retrieval signal.
const QUERY_STOP: &[&str] = &[
    "и",
    "в",
    "во",
    "на",
    "по",
    "с",
    "со",
    "к",
    "ко",
    "у",
    "о",
    "об",
    "от",
    "до",
    "за",
    "из",
    "для",
    "что",
    "как",
    "это",
    "какой",
    "какая",
    "какое",
    "какие",
    "чем",
    "при",
    "про",
    "или",
    "но",
    "а",
    "не",
    "the",
    "of",
    "to",
    "in",
    "and",
    "for",
    "is",
    "are",
    "was",
    "were",
    "be",
    "on",
    "or",
    "with",
    "it",
    "this",
    "that",
    "what",
    "how",
    "which",
    "who",
    "why",
    "when",
    "where",
    "a",
    "an",
    "as",
    "by",
    "at",
];

fn query_terms(query: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    words(query).filter(|w| w.chars().count() >= 2 && !QUERY_STOP.contains(&w.as_str())).filter(|w| seen.insert(w.clone())).collect()
}

/// Character trigrams of lowercase words with word boundaries: inflection and typos still overlap.
fn ngrams(s: &str) -> Vec<u64> {
    let mut out = Vec::new();
    for w in s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()) {
        let chars: Vec<char> = w.chars().flat_map(char::to_lowercase).map(|c| if c == 'ё' { 'е' } else { c }).collect();
        let mut padded: Vec<char> = Vec::with_capacity(chars.len() + 2);
        padded.push('^');
        padded.extend(chars);
        padded.push('$');
        for win in padded.windows(3) {
            let mut h = 0xcbf2_9ce4_8422_2325_u64;
            for c in win {
                h ^= *c as u64;
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
            out.push(h);
        }
    }
    out
}

/// Reciprocal rank fusion constant (Cormack et al., SIGIR 2009).
const RRF_K: f64 = 60.0;
/// BM25 and n-gram list weights in RRF.
const LEX_WEIGHT: f64 = 1.2;
const VEC_WEIGHT: f64 = 1.0;

/// BM25 (k1 = 1.2, b = 0.75) + character n-grams + RRF + deterministic rerank.
/// A query whose words and n-grams are all absent from the corpus returns nothing.
#[derive(Default)]
pub struct Index {
    chunks: Vec<Chunk>,
    /// word -> (chunk, its term frequency in that chunk).
    postings: HashMap<Box<str>, Vec<(u32, u32)>>,
    /// Indexed words of each chunk (its `section` plus its text).
    lengths: Vec<u32>,
    avgdl: f64,
    /// n-gram hash -> (chunk, tf-idf weight).
    ngram_postings: HashMap<u64, Vec<(u32, f32)>>,
    ngram_norms: Vec<f32>,
}

impl Index {
    pub fn build(chunks: Vec<Chunk>) -> Index {
        let mut postings: HashMap<Box<str>, Vec<(u32, u32)>> = HashMap::new();
        let mut lengths = Vec::with_capacity(chunks.len());
        let mut doc_ngrams: Vec<HashMap<u64, u32>> = Vec::with_capacity(chunks.len());
        for (i, c) in chunks.iter().enumerate() {
            let mut tf: HashMap<String, u32> = HashMap::new();
            let mut len = 0u32;
            // The file name too: «в вашем проекте» must reach Проект/*.md, not lecture slides.
            let combined = format!("{} {} {}", c.name, c.section, c.text);
            for w in words(&combined) {
                *tf.entry(stem(&w)).or_default() += 1;
                len += 1;
            }
            for (w, n) in tf {
                postings.entry(w.into_boxed_str()).or_default().push((i as u32, n));
            }
            lengths.push(len);
            let mut ng: HashMap<u64, u32> = HashMap::new();
            for g in ngrams(&combined) {
                *ng.entry(g).or_default() += 1;
            }
            doc_ngrams.push(ng);
        }
        let avgdl = lengths.iter().sum::<u32>() as f64 / lengths.len().max(1) as f64;
        let n_docs = chunks.len() as f64;
        let mut df: HashMap<u64, u32> = HashMap::new();
        for ng in &doc_ngrams {
            for g in ng.keys() {
                *df.entry(*g).or_default() += 1;
            }
        }
        let mut ngram_postings: HashMap<u64, Vec<(u32, f32)>> = HashMap::new();
        let mut ngram_norms = Vec::with_capacity(chunks.len());
        for (i, ng) in doc_ngrams.into_iter().enumerate() {
            let mut norm = 0.0_f64;
            for (g, tf) in ng {
                let d = f64::from(df[&g]);
                let idf = (1.0 + (n_docs - d + 0.5) / (d + 0.5)).ln();
                let w = (1.0 + f64::from(tf).ln()) * idf;
                norm += w * w;
                ngram_postings.entry(g).or_default().push((i as u32, w as f32));
            }
            ngram_norms.push(norm.sqrt() as f32);
        }
        Index { chunks, postings, lengths, avgdl, ngram_postings, ngram_norms }
    }

    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    fn bm25_scores(&self, query: &str, limit: usize) -> Vec<(u32, f64)> {
        let mut scores: HashMap<u32, f64> = HashMap::new();
        // QUERY_STOP: a rare filler word («и») would otherwise score like a content term;
        // stems dedupe («транзакции», «транзакций» — one term, not two).
        let mut seen = HashSet::new();
        for w in words(query).filter(|w| !QUERY_STOP.contains(&w.as_str())) {
            let s = stem(&w);
            if !seen.insert(s.clone()) {
                continue;
            }
            let Some(ps) = self.postings.get(s.as_str()) else { continue };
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
        ranked.truncate(limit);
        ranked
    }

    fn vector_scores(&self, query: &str, limit: usize) -> Vec<(u32, f64)> {
        if self.chunks.is_empty() {
            return Vec::new();
        }
        let mut q: HashMap<u64, u32> = HashMap::new();
        for g in ngrams(query) {
            *q.entry(g).or_default() += 1;
        }
        let n_docs = self.chunks.len() as f64;
        let mut dot: HashMap<u32, f64> = HashMap::new();
        let mut qnorm = 0.0_f64;
        for (g, tf) in q {
            let Some(ps) = self.ngram_postings.get(&g) else { continue };
            let d = ps.len() as f64;
            let idf = (1.0 + (n_docs - d + 0.5) / (d + 0.5)).ln();
            let w = (1.0 + f64::from(tf).ln()) * idf;
            qnorm += w * w;
            for &(doc, dw) in ps {
                *dot.entry(doc).or_default() += w * f64::from(dw);
            }
        }
        if qnorm == 0.0 {
            return Vec::new();
        }
        qnorm = qnorm.sqrt();
        let mut ranked: Vec<(u32, f64)> = dot
            .into_iter()
            .filter_map(|(doc, s)| {
                let norm = f64::from(self.ngram_norms[doc as usize]);
                let cos = if norm > 0.0 { s / (qnorm * norm) } else { 0.0 };
                (cos >= 0.22).then_some((doc, cos))
            })
            .collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        ranked.truncate(limit);
        ranked
    }

    /// Pure BM25 ranking for evaluation and tests.
    pub fn search_bm25(&self, query: &str, k: usize) -> Vec<&Chunk> {
        self.bm25_scores(query, k).into_iter().map(|(i, _)| &self.chunks[i as usize]).collect()
    }

    /// Reranks fused candidates with query-term coverage, phrase hits and section hits.
    fn rerank(&self, query: &str, fused: &[(u32, f64)], k: usize) -> Vec<&Chunk> {
        let terms: Vec<String> = query_terms(query).iter().map(|t| stem(t)).collect();
        let qwords: Vec<String> = words(query).collect();
        let pairs: Vec<(String, String)> = qwords.windows(2).map(|w| (w[0].clone(), w[1].clone())).collect();
        let top = fused.first().map_or(1.0, |(_, s)| *s);
        let mut out: Vec<(u32, f64)> = fused
            .iter()
            .map(|&(doc, rrf)| {
                let c = &self.chunks[doc as usize];
                let chunk_terms: HashSet<String> = words(&format!("{} {} {}", c.name, c.section, c.text)).map(|w| stem(&w)).collect();
                let matched = terms.iter().filter(|t| chunk_terms.contains(*t)).count();
                let coverage = if terms.is_empty() { 0.0 } else { matched as f64 / terms.len() as f64 };
                let section_terms: HashSet<String> = words(&c.section).map(|w| stem(&w)).collect();
                let section = if terms.is_empty() { 0.0 } else { terms.iter().filter(|t| section_terms.contains(*t)).count() as f64 / terms.len() as f64 };
                let cwords: Vec<String> = words(&format!("{} {}", c.section, c.text)).collect();
                let phrase = if pairs.is_empty() {
                    0.0
                } else {
                    pairs.iter().filter(|(a, b)| cwords.windows(2).any(|w| w[0] == *a && w[1] == *b)).count() as f64 / pairs.len() as f64
                };
                let score = 0.45 * (rrf / top) + 0.30 * coverage + 0.15 * phrase + 0.10 * section;
                (doc, score)
            })
            .collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        out.truncate(k);
        out.into_iter().map(|(i, _)| &self.chunks[i as usize]).collect()
    }

    /// The `k` best chunks for `query`, best first; empty when nothing matches.
    pub fn search(&self, query: &str, k: usize) -> Vec<&Chunk> {
        // Stop-word-only queries ("как это") must inject nothing: their common trigrams would
        // surface weakly related chunks. Retrieval only narrows the corpus, never invents matches.
        if k == 0 || self.chunks.is_empty() || query_terms(query).is_empty() {
            return Vec::new();
        }
        let cand = (k * 5).max(16);
        let lex = self.bm25_scores(query, cand);
        let vec = self.vector_scores(query, cand);
        if lex.is_empty() && vec.is_empty() {
            return Vec::new();
        }
        let mut fused: HashMap<u32, f64> = HashMap::new();
        for (rank, &(doc, _)) in lex.iter().enumerate() {
            *fused.entry(doc).or_default() += LEX_WEIGHT / (RRF_K + rank as f64 + 1.0);
        }
        for (rank, &(doc, _)) in vec.iter().enumerate() {
            *fused.entry(doc).or_default() += VEC_WEIGHT / (RRF_K + rank as f64 + 1.0);
        }
        let mut list: Vec<(u32, f64)> = fused.into_iter().collect();
        list.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        list.truncate(cand.min(24));
        self.rerank(query, &list, k)
    }

    /// The `k` best chunks for `query`, rendered for a turn; empty for no match. Chunks that
    /// do not fit the turn budget are skipped: the budget is spent on the next ones in rank.
    pub fn retrieve(&self, query: &str, k: usize) -> String {
        let mut s = String::new();
        let mut used = 0;
        for c in self.search(query, k) {
            // The rendered block (tags, section attrs) is what the budget must cover, not the bare text.
            let rendered = render(std::slice::from_ref(&c));
            let t = tokens(&rendered);
            if used + t > TURN_TOKENS {
                continue;
            }
            used += t;
            s.push_str(&rendered);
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
    fn hybrid_finds_morphological_matches_bm25_misses() {
        let ix = Index::build(
            [
                chunk("c", "kafka.md", "# Kafka\nПартиции делятся между консьюмерами, порядок гарантируется внутри партиции."),
                chunk("c", "go.md", "# Go\nГорутина — лёгкий поток со стеком от двух килобайт."),
            ]
            .concat(),
        );
        let query = "партиция консьюмер";
        // Stems fold «партиция»/«партиции» and «консьюмер»/«консьюмерами»: BM25 bridges the
        // inflection on its own, the character n-grams stay as the fallback.
        assert_eq!(ix.search_bm25(query, 3).first().map(|c| c.name.as_str()), Some("kafka.md"), "BM25 on stems");
        let hits = ix.search(query, 2);
        assert_eq!(hits.first().map(|c| c.name.as_str()), Some("kafka.md"), "character n-grams recover inflected forms");
        assert_eq!(ix.search("xyzzy плоскость", 3).len(), 0, "similarity floor still rejects unrelated text");
    }

    #[test]
    fn rerank_prefers_chunks_covering_more_query_terms() {
        let ix = Index::build(
            [
                chunk("c", "kafka.md", "# Kafka\nКлюч хешируется в партицию; консьюмеры читают партиции и делают rebalance."),
                chunk("c", "spam.md", "# Kafka\nKafka Kafka Kafka Kafka."),
                chunk("c", "other.md", "# Go\nГорутины и каналы."),
            ]
            .concat(),
        );
        let hits = ix.search("как хешируется ключ в партицию kafka", 3);
        assert_eq!(hits[0].name, "kafka.md");
        assert!(hits.iter().all(|c| c.name != "other.md"), "unrelated Go chunk is not retrieved");
    }

    #[test]
    fn hybrid_beats_bm25_on_inflected_questions() {
        let docs = [
            ("kafka.md", "# Kafka\nПартиции делятся между консьюмерами; ключ хешируется в партицию; порядок внутри партиции."),
            ("pg.md", "# PostgreSQL\nТранзакции MVCC и уровни изоляции; индексы B-tree ускоряют выборки."),
            ("go.md", "# Go\nГорутины легче потоков; каналы синхронизируют их без блокировок."),
            ("redis.md", "# Redis\nКэш хранит строки и списки в памяти; TTL удаляет устаревшие ключи."),
            ("http.md", "# HTTP\nМетоды и коды ответов; кэширование и идемпотентность запросов."),
        ];
        let ix = Index::build(docs.iter().flat_map(|(name, text)| chunk("c", name, text)).collect());
        let cases = [
            ("партиция консьюмер", "kafka.md"),
            ("транзакция изоляция индекс", "pg.md"),
            ("горутина канал", "go.md"),
            ("кэши ttl память", "redis.md"),
            ("идемпотентный запрос", "http.md"),
            ("устаревший ключ кэш", "redis.md"),
        ];
        let hits = |list: Vec<&Chunk>, want: &str| usize::from(list.first().is_some_and(|c| c.name == want));
        let bm25: usize = cases.iter().map(|(q, want)| hits(ix.search_bm25(q, 1), want)).sum();
        let hybrid: usize = cases.iter().map(|(q, want)| hits(ix.search(q, 1), want)).sum();
        assert!(hybrid >= bm25, "hybrid {hybrid}/{} must not lose to BM25 {bm25}/{} on inflected queries", cases.len(), cases.len());
        assert!(hybrid >= 5, "hybrid top-1 recall {hybrid}/{}", cases.len());
    }

    /// «Статус платежа» spoken by the interviewer, «статуса платежа» written in the doc: the
    /// stems must bridge the inflection without any trigram rescue.
    #[test]
    fn an_inflected_query_hits_by_stems_where_bm25_words_differ() {
        let ix = Index::build(
            [
                chunk("c", "tz.md", "# ТЗ\nСтатус платежа перепроверяется у провайдера; возвраты сверх порога согласовывает управляющий."),
                chunk("c", "other.md", "# Прочее\nПартиции Kafka и rebalance консьюмеров."),
            ]
            .concat(),
        );
        let q = "как обрабатывается неопределённый статус платежа и правила возврата";
        assert!(ix.search_bm25(q, 2).iter().all(|c| c.name == "tz.md"), "BM25 alone, on stems");
        let hits = ix.search(q, 2);
        assert_eq!(hits.first().map(|c| c.name.as_str()), Some("tz.md"));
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
