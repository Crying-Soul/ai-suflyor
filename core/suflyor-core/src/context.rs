//! Per-call context. Three nodes of one shape: the profile (shared by
//! every call), a folder (a company or project) and a call (one round). Each node is a directory
//! with `context.md`, `meta.json` (`{title, glossary}`) and `files/` (md, txt, pdf).
//! The assembled text goes into the system prompt, stable parts first, so the prompt cache holds.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use protocol::ContextPart as Part;
use serde::{Deserialize, Serialize};
use tracing::warn;

/// The token estimate lives in `rag` (one heuristic, one place) and is re-exported here.
pub use rag::tokens;

/// One document may take at most this many tokens; the rest is cut and the UI warned.
const DOC_TOKENS: u64 = 60_000;
/// The whole context (documents, notes, earlier summaries) stays under this.
const TOTAL_TOKENS: u64 = 150_000;
/// Earlier calls of the folder whose summaries go into the context.
const PREVIOUS_CALLS: usize = 3;
/// Whisper reads ~224 tokens of prompt; the glossary takes at most this many characters of it.
const GLOSSARY_CHARS: usize = 600;

#[derive(Debug, Default, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Meta {
    pub title: String,
    pub glossary: Vec<String>,
    /// Interview stage of a call: hr, tech, system_design, final (empty: not set).
    pub stage: String,
    /// Call mode: empty or "interview", or "exam". Exams are always isolated.
    pub mode: String,
    /// Isolated call: only this call and its folder; no profile, earlier calls or base glossary.
    pub isolated: bool,
}

/// How the call is used. Kept as a string in `meta.json` so an unknown value means interview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallMode {
    Interview,
    Exam,
}

impl CallMode {
    pub fn parse(s: &str) -> Self {
        if s.trim().eq_ignore_ascii_case("exam") { Self::Exam } else { Self::Interview }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Interview => "interview",
            Self::Exam => "exam",
        }
    }
}

impl Meta {
    pub fn call_mode(&self) -> CallMode {
        CallMode::parse(&self.mode)
    }
}

/// Exam mode is intrinsic: only the exam call and its subject folder, never the profile.
fn mode_focus(mode: CallMode, stage: &str) -> Option<String> {
    match mode {
        CallMode::Exam => Some(
            "Exam / online test: the other side is an examiner or a test. Answer only the graded question from this call and its folder materials; no personal experience, motivation or salary unless asked directly.".into(),
        ),
        CallMode::Interview => stage_focus(stage).map(str::to_string),
    }
}

/// What the answers should stress at each interview stage (`Meta::stage`).
fn stage_focus(stage: &str) -> Option<&'static str> {
    Some(match stage {
        "hr" => "HR screen: motivation, expectations, conditions and culture fit. Short, positive answers without deep technical detail.",
        "tech" => "Technical interview: precise and correct answers with trade-offs, backed by the user's real experience.",
        "system_design" => "System design interview: clarify requirements and load first, then components, data, scaling and trade-offs.",
        "final" => "Final interview, often with a manager: impact, ownership, motivation, how the user works in a team.",
        _ => return None,
    })
}

#[derive(Debug, Default)]
pub struct Node {
    pub dir: PathBuf,
    pub meta: Meta,
    /// context.md
    pub notes: String,
    /// (file name, text) of every readable file in files/, sorted by name.
    pub files: Vec<(String, String)>,
}

impl Node {
    /// A missing directory or file reads as empty: a new node has nothing yet.
    pub fn load(dir: &Path) -> Node {
        let meta = std::fs::read_to_string(dir.join("meta.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).map_err(|e| warn!("{}: {e}", dir.join("meta.json").display())).ok())
            .unwrap_or_default();
        let notes = std::fs::read_to_string(dir.join("context.md")).unwrap_or_default();
        let mut files = Vec::new();
        let fdir = dir.join("files");
        let mut paths = Vec::new();
        collect_files(&fdir, &fdir, &mut paths);
        paths.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, p) in paths {
            match file_text(&p) {
                Ok(Some(t)) => files.push((name, t)),
                Ok(None) => {}
                Err(e) => warn!("{}: {e:#}", p.display()),
            }
        }
        Node { dir: dir.to_path_buf(), meta, notes, files }
    }

    fn title(&self) -> String {
        if self.meta.title.trim().is_empty() {
            self.dir.file_name().map_or_else(Default::default, |n| n.to_string_lossy().into_owned())
        } else {
            self.meta.title.trim().to_string()
        }
    }
}

/// Files under `files/`, recursively, with `/`-separated names relative to `root`.
/// The UI's `.text` extraction cache and symlinks are skipped.
fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        if name == ".text" || name.contains('\\') || name.contains(':') {
            continue;
        }
        let p = e.path();
        if ft.is_dir() {
            collect_files(root, &p, out);
        } else if ft.is_file()
            && let Ok(rel) = p.strip_prefix(root)
        {
            let name = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
            out.push((name, p));
        }
    }
}

/// Text of a context file: md/txt as is, pdf and docx through a cached extraction. Other types are skipped.
fn file_text(path: &Path) -> Result<Option<String>> {
    let ext = path.extension().map_or_else(Default::default, |e| e.to_string_lossy().to_lowercase());
    match ext.as_str() {
        "md" | "txt" => Ok(Some(std::fs::read_to_string(path)?)),
        "pdf" | "docx" => doc_text(path).map(Some),
        _ => Ok(None),
    }
}

/// `files/.text/<name>.txt` next to a PDF. It is rebuilt only when missing or older than the PDF,
/// so a hand-corrected extraction survives.
pub fn pdf_cache(pdf: &Path) -> PathBuf {
    let name = pdf.file_name().unwrap_or_default().to_string_lossy();
    pdf.parent().unwrap_or_else(|| Path::new(".")).join(".text").join(format!("{name}.txt"))
}

/// Text of a PDF or DOCX (by extension), cached in `files/.text` like `pdf_text`.
pub fn doc_text(path: &Path) -> Result<String> {
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("docx")) {
        return pdf_text(path);
    }
    let cache = pdf_cache(path);
    let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    if let (Some(c), Some(p)) = (modified(&cache), modified(path))
        && c >= p
    {
        return Ok(std::fs::read_to_string(&cache)?);
    }
    let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    let text = tidy(&crate::docx::text(&bytes).with_context(|| format!("extract text from {}", path.display()))?);
    std::fs::create_dir_all(cache.parent().unwrap())?;
    std::fs::write(&cache, &text)?;
    Ok(text)
}

pub fn pdf_text(pdf: &Path) -> Result<String> {
    let cache = pdf_cache(pdf);
    let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    if let (Some(c), Some(p)) = (modified(&cache), modified(pdf))
        && c >= p
    {
        return Ok(std::fs::read_to_string(&cache)?);
    }
    let bytes = std::fs::read(pdf).with_context(|| format!("read {}", pdf.display()))?;
    // pdf-extract panics on some malformed fonts; a bad file must not take the core down.
    let text = crate::panics::tolerate(|| pdf_extract::extract_text_from_mem(&bytes))
        .map_err(|_| anyhow::anyhow!("PDF parser crashed on {}", pdf.display()))?
        .with_context(|| format!("extract text from {}", pdf.display()))?;
    let text = tidy(&text);
    std::fs::create_dir_all(cache.parent().unwrap())?;
    std::fs::write(&cache, &text)?;
    Ok(text)
}

/// PDF text comes with ragged spacing: trim lines, keep at most one blank line in a row.
fn tidy(s: &str) -> String {
    let mut out = String::new();
    let mut blank = 0;
    for line in s.lines().map(str::trim_end) {
        if line.trim().is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(line);
        out.push('\n');
    }
    out.trim().to_string()
}

#[derive(Debug, Default)]
pub struct Assembled {
    /// The block appended to the system prompt (small context) and the brief's source material.
    pub text: String,
    /// Hash of every loaded material, including files that did not fit in `text`: the brief cache
    /// key must change when a skipped file changes.
    pub key: String,
    /// `text` without the file documents: the system context when a brief stands in for the files.
    pub body: String,
    /// The files as retrieval chunks (`rag`): searched per question when the brief stands in.
    pub corpus: Vec<rag::Chunk>,
    pub glossary: Vec<String>,
    /// The same terms grouped by layer, highest priority first; a term is in one layer only.
    pub glossary_parts: Vec<protocol::GlossaryPart>,
    pub parts: Vec<Part>,
    pub warnings: Vec<String>,
    /// Documents that did not fit in the system prompt at all (reported as one warning).
    pub skipped: usize,
    /// Tokens kept free for notes that are not rendered yet, so documents cannot crowd them out.
    pub(crate) reserve: u64,
    /// The same reservation for the notes-only `body` block.
    pub(crate) body_reserve: u64,
    pub title: String,
    pub folder: String,
}

/// FNV-1a over every loaded file, note and metadata: stable across builds and cheap.
struct Fingerprint(u64);

impl Fingerprint {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn feed(&mut self, s: &str) {
        for b in s.bytes() {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        self.0 = (self.0 ^ 0xff).wrapping_mul(0x0100_0000_01b3);
    }

    fn hex(self) -> String {
        format!("{:016x}", self.0)
    }
}

fn feed_node(fp: &mut Fingerprint, tag: &str, node: &Node) {
    fp.feed(tag);
    fp.feed(&node.title());
    fp.feed(&node.meta.stage);
    fp.feed(node.meta.call_mode().as_str());
    for g in &node.meta.glossary {
        fp.feed(g);
    }
    fp.feed(&node.notes);
    for (name, text) in &node.files {
        fp.feed(name);
        fp.feed(text);
    }
}

impl Assembled {
    pub fn tokens(&self) -> u64 {
        tokens(&self.text)
    }

    /// Cuts `body` to the per-document budget of what is left of the total; None when it does not
    /// fit at all. `used`: tokens already in the target block; `reserve`: tokens kept for later notes.
    fn fit(&mut self, name: &str, notes: bool, body: &str, used: u64, reserve: u64) -> Option<(String, bool)> {
        let body = body.trim();
        if body.is_empty() {
            return None;
        }
        let left = TOTAL_TOKENS.saturating_sub(used).saturating_sub(reserve);
        let cap = DOC_TOKENS.min(left);
        if cap < 200 && !(notes && tokens(body) <= left) {
            if notes {
                self.warnings.push(format!("{name}: заметки не поместились, бюджет {TOTAL_TOKENS} токенов исчерпан"));
            } else {
                self.skipped += 1;
            }
            return None;
        }
        let (body, truncated) = cut(body, cap);
        if truncated {
            self.warnings.push(format!("{name}: {}обрезано до ~{cap} токенов", if notes { "заметки " } else { "" }));
        }
        Some((body, truncated))
    }

    /// Adds a document block cut to the per-document and total budget, leaving room for notes.
    fn push(&mut self, name: String, tag: &str, attrs: &str, body: &str) {
        let used = self.tokens();
        let reserve = self.reserve;
        let Some((body, truncated)) = self.fit(&name, false, body, used, reserve) else {
            self.parts.push(Part { name, tokens: 0, truncated: true });
            return;
        };
        self.push_block(&name, tag, attrs, &body, truncated);
    }

    /// Adds notes to `text` with priority over documents still waiting for room.
    fn push_note(&mut self, name: String, tag: &str, attrs: &str, body: &str) {
        let planned = note_slots(body);
        let used = self.tokens();
        let fitted = self.fit(&name, true, body, used, 0);
        self.reserve = self.reserve.saturating_sub(planned);
        let Some((body, truncated)) = fitted else {
            self.parts.push(Part { name, tokens: 0, truncated: true });
            return;
        };
        self.push_block(&name, tag, attrs, &body, truncated);
    }

    fn push_block(&mut self, name: &str, tag: &str, attrs: &str, body: &str, truncated: bool) {
        let open = if attrs.is_empty() { format!("<{tag}>") } else { format!("<{tag} {attrs}>") };
        self.text.push_str(&format!("{open}\n{body}\n</{tag}>\n\n"));
        self.parts.push(Part { name: name.to_string(), tokens: tokens(body), truncated });
    }

    /// Appends a notes block to `body` (the system context when a brief stands in for the files).
    /// `protect`: this block is one of the node notes reserved in `body_reserve`.
    fn push_body(&mut self, tag: &str, attrs: &str, body: &str, protect: bool) {
        let planned = if protect { note_slots(body) } else { 0 };
        let reserve = if protect { self.body_reserve.saturating_sub(planned) } else { self.body_reserve };
        let used = tokens(&self.body);
        let fitted = self.fit(tag, true, body, used, reserve);
        if protect {
            self.body_reserve = self.body_reserve.saturating_sub(planned);
        }
        let Some((body, _)) = fitted else { return };
        let open = if attrs.is_empty() { format!("<{tag}>") } else { format!("<{tag} {attrs}>") };
        self.body.push_str(&format!("{open}\n{body}\n</{tag}>\n\n"));
    }

    /// `label`: how the UI names the node; `source`: the same in the prompt. Without notes the tag
    /// still carries the node's title, so the model knows the company even from documents alone.
    /// `lead`: a line put before the notes (the stage of a call).
    fn push_node(&mut self, node: &Node, label: &str, source: &str, tag: &str, attrs: &str, lead: Option<&str>) {
        let notes = node_notes(node, lead);
        self.push_note(format!("{label}: context.md"), tag, attrs, &notes);
        self.push_body(tag, attrs, &notes, true);
        for (name, text) in &node.files {
            self.push(format!("{label}: {name}"), "document", &format!("source=\"{source}\" name=\"{}\"", attr(name)), text);
            self.corpus.extend(rag::chunk(source, name, text));
        }
    }
}

fn node_notes(node: &Node, lead: Option<&str>) -> String {
    let notes = if node.notes.trim().is_empty() { node.title() } else { node.notes.clone() };
    match lead {
        Some(l) => format!("{l}\n\n{notes}"),
        None => notes,
    }
}

/// Tokens reserved for one notes block including its XML wrapper and a small safety margin.
fn note_slots(body: &str) -> u64 {
    tokens(body.trim()).min(DOC_TOKENS).saturating_add(64)
}

fn attr(s: &str) -> String {
    s.replace('"', "'")
}

/// Cuts `s` to about `max` tokens at a line break, with a marker saying how much was dropped.
fn cut(s: &str, max: u64) -> (String, bool) {
    if tokens(s) <= max {
        return (s.to_string(), false);
    }
    let keep_chars = (max * 3) as usize;
    let mut end = s.char_indices().nth(keep_chars).map_or(s.len(), |(i, _)| i);
    if let Some(nl) = s[..end].rfind('\n').filter(|&nl| nl > end / 2) {
        end = nl;
    }
    let dropped = s[end..].chars().count();
    (format!("{}\n[обрезано: ещё {dropped} символов]", &s[..end]), true)
}

/// The folder of a call: `<folder>/calls/<call>`.
pub fn folder_of(call: &Path) -> Option<&Path> {
    call.parent().filter(|p| p.file_name().is_some_and(|n| n == "calls")).and_then(Path::parent)
}

/// Summaries of the calls in the same folder that sort before this one (names start with the
/// date), newest first.
fn previous_summaries(call: &Path) -> Vec<(String, String)> {
    let Some(calls) = call.parent() else { return Vec::new() };
    let me = call.file_name().unwrap_or_default();
    let dirs = crate::call::sorted_subdirs(calls);
    dirs.iter()
        .rev()
        .filter(|d| d.file_name().is_some_and(|n| n < me))
        .filter_map(|d| {
            let s = std::fs::read_to_string(d.join("summary.md")).ok()?;
            Some((Node::load(d).title(), s))
        })
        .take(PREVIOUS_CALLS)
        .collect()
}

/// Profile, then folder, earlier calls and this call: the order changes least to most often.
/// `fallback_about` is the old config `userContext`, used while no profile exists.
pub fn assemble(profile_dir: &Path, call: Option<&Path>, fallback_about: &str, base_glossary: &[String]) -> Assembled {
    let mut a = Assembled::default();
    let mut fp = Fingerprint::new();
    let profile = Node::load(profile_dir);
    let call_node = call.map(Node::load);
    let folder_node = call.and_then(folder_of).map(Node::load);
    let mode = call_node.as_ref().map_or(CallMode::Interview, |n| n.meta.call_mode());
    let isolated = mode == CallMode::Exam || call_node.as_ref().is_some_and(|n| n.meta.isolated);
    let prev = if isolated { Vec::new() } else { call.map_or_default(previous_summaries) };
    let about = if isolated {
        ""
    } else if profile.notes.trim().is_empty() {
        fallback_about
    } else {
        profile.notes.as_str()
    };
    // Notes are small and must survive any amount of files: reserve room for them before documents.
    let mut reserve = note_slots(about);
    if let Some(f) = &folder_node {
        reserve = reserve.saturating_add(note_slots(&node_notes(f, None)));
    }
    if let Some(n) = &call_node {
        let lead = mode_focus(mode, n.meta.stage.trim());
        reserve = reserve.saturating_add(note_slots(&node_notes(n, lead.as_deref())));
    }
    a.reserve = reserve.min(TOTAL_TOKENS);
    a.body_reserve = a.reserve;

    if !isolated {
        feed_node(&mut fp, "profile", &profile);
        a.push_note("Обо мне: context.md".into(), "about_user", "", about);
        a.push_body("about_user", "", about, true);
        for (name, text) in &profile.files {
            a.push(format!("Обо мне: {name}"), "document", &format!("source=\"profile\" name=\"{}\"", attr(name)), text);
            a.corpus.extend(rag::chunk("profile", name, text));
        }
    }
    let mut glossaries: Vec<(protocol::GlossaryLayer, Vec<String>)> =
        if isolated { Vec::new() } else { vec![(protocol::GlossaryLayer::Profile, profile.meta.glossary.clone())] };

    if let Some(node) = &call_node {
        feed_node(&mut fp, "call", node);
        a.title = node.title();
        if let Some(f) = &folder_node {
            feed_node(&mut fp, "folder", f);
            a.folder = f.title();
            a.push_node(f, "Папка", "company", "company", &format!("name=\"{}\"", attr(&a.folder)), None);
            if !isolated && !prev.is_empty() {
                let body = prev.iter().map(|(t, s)| format!("## {t}\n{}", s.trim())).collect::<Vec<_>>().join("\n\n");
                fp.feed("previous_calls");
                fp.feed(&body);
                a.push("Прошлые звонки".into(), "previous_calls", "", &body);
                a.push_body("previous_calls", "", &body, false);
            }
            glossaries.insert(0, (protocol::GlossaryLayer::Folder, f.meta.glossary.clone()));
        }
        let focus = mode_focus(mode, node.meta.stage.trim());
        let mut attrs = format!("title=\"{}\"", attr(&a.title));
        if mode == CallMode::Exam {
            attrs.push_str(" mode=\"exam\"");
        } else if focus.is_some() {
            attrs.push_str(&format!(" stage=\"{}\"", node.meta.stage.trim()));
        }
        a.push_node(node, "Звонок", "call", "this_call", &attrs, focus.as_deref());
        glossaries.insert(0, (protocol::GlossaryLayer::Call, node.meta.glossary.clone()));
    }
    fp.feed("isolated");
    fp.feed(if isolated { "1" } else { "0" });
    fp.feed("mode");
    fp.feed(mode.as_str());
    if !isolated {
        fp.feed("about");
        fp.feed(fallback_about);
        for g in base_glossary {
            fp.feed(g);
        }
    }
    if a.skipped > 0 {
        a.warnings
            .push(format!("Файлов не поместилось в системный промпт: {} (лимит {TOTAL_TOKENS} токенов); они ищутся по каждому вопросу через RAG.", a.skipped));
    }
    a.key = fp.hex();
    if !isolated {
        glossaries.push((protocol::GlossaryLayer::Config, base_glossary.to_vec()));
    }
    // Terms found in the loaded materials come after explicit glossaries: they add spelling
    // hints from headings, code and repeated names without user maintenance.
    let mut materials: Vec<&Node> = Vec::new();
    if !isolated {
        materials.push(&profile);
    }
    if let Some(f) = &folder_node {
        materials.push(f);
    }
    if let Some(n) = &call_node {
        materials.push(n);
    }
    glossaries.push((protocol::GlossaryLayer::Auto, auto_glossary(&materials)));
    let lists: Vec<Vec<String>> = glossaries.iter().map(|(_, g)| g.clone()).collect();
    a.glossary = merge_glossary(&lists);
    a.glossary_parts = glossary_parts(&a.glossary, &glossaries);
    a
}

/// Terms grouped by the first layer that declares them; empty layers are left out.
fn glossary_parts(merged: &[String], layers: &[(protocol::GlossaryLayer, Vec<String>)]) -> Vec<protocol::GlossaryPart> {
    let mut out: Vec<protocol::GlossaryPart> = Vec::new();
    for term in merged {
        let layer = layers.iter().find(|(_, g)| g.iter().any(|t| t.to_lowercase() == term.to_lowercase())).map_or(protocol::GlossaryLayer::Auto, |(l, _)| *l);
        match out.last_mut() {
            Some(p) if p.layer == layer => p.terms.push(term.clone()),
            _ => out.push(protocol::GlossaryPart { layer, terms: vec![term.clone()] }),
        }
    }
    out
}

/// Highest priority first; case-insensitive dedupe; cut to what whisper's prompt can hold.
fn merge_glossary(lists: &[Vec<String>]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut len = 0;
    for term in lists.iter().flatten().map(|t| t.trim()).filter(|t| !t.is_empty()) {
        if out.iter().any(|o| o.to_lowercase() == term.to_lowercase()) {
            continue;
        }
        let chars = term.chars().count() + 2;
        if len + chars > GLOSSARY_CHARS {
            continue;
        }
        len += chars;
        out.push(term.to_string());
    }
    out
}

/// Common English words and template headings that are not glossary terms.
const GLOSSARY_STOP: &[&str] = &[
    "the",
    "this",
    "that",
    "what",
    "how",
    "why",
    "when",
    "where",
    "which",
    "who",
    "you",
    "your",
    "our",
    "we",
    "they",
    "and",
    "but",
    "for",
    "with",
    "from",
    "have",
    "has",
    "was",
    "were",
    "will",
    "would",
    "can",
    "could",
    "should",
    "about",
    "into",
    "over",
    "under",
    "also",
    "only",
    "just",
    "more",
    "most",
    "some",
    "any",
    "all",
    "not",
    "yes",
    "if",
    "or",
    "in",
    "on",
    "at",
    "to",
    "of",
    "is",
    "are",
    "be",
    "do",
    "does",
    "did",
    "it",
    "its",
    "as",
    "by",
    "an",
    "опыт",
    "стек",
    "компания",
    "вакансия",
    "люди",
    "цели",
    "интервьюер",
    "заметки",
    "вопросы",
    "ответы",
    "итог",
    "темы",
    "пример",
];

fn trim_term(s: &str) -> &str {
    let t = s.trim().trim_matches(|c: char| !c.is_alphanumeric() && !matches!(c, '+' | '#' | '/' | '.' | '-' | '_'));
    t.trim_end_matches(['.', '/', '-', '_'])
}

fn tech_token(w: &str) -> bool {
    w.chars().skip(1).any(|c| c.is_ascii_uppercase()) || w.chars().any(|c| c.is_ascii_digit()) || w.chars().any(|c| matches!(c, '+' | '#' | '/' | '.' | '_'))
}

fn glossary_ok(term: &str, require_latin: bool) -> bool {
    let t = trim_term(term);
    let chars = t.chars().count();
    let words: Vec<&str> = t.split_whitespace().collect();
    if !(2..=40).contains(&chars) || words.is_empty() || words.len() > 3 {
        return false;
    }
    if require_latin && !t.chars().any(|c| c.is_ascii_alphabetic()) {
        return false;
    }
    let latin = t.chars().any(|c| c.is_ascii_alphabetic());
    let cyrillic = t.chars().any(|c| ('\u{400}'..='\u{4ff}').contains(&c));
    if latin && cyrillic {
        return false; // mixed compounds like "TCP-соединении" are prose, not spelling hints
    }
    let first = words[0].to_lowercase();
    !GLOSSARY_STOP.contains(&first.as_str())
}

fn push_marked(text: &str, out: &mut Vec<(String, u8)>) {
    for part in text.split('`').skip(1).step_by(2) {
        let t = trim_term(part);
        if !part.contains('\n') && glossary_ok(t, false) {
            out.push((t.to_string(), 3));
        }
    }
    for part in text.split("**").skip(1).step_by(2) {
        let t = trim_term(part);
        if !part.contains('\n') && glossary_ok(t, false) {
            out.push((t.to_string(), 3));
        }
    }
}

fn push_auto_terms(text: &str, out: &mut Vec<(String, u8)>) {
    push_marked(text, out);
    for line in text.lines() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix('#') {
            let rest = rest.trim_start_matches('#').trim();
            if trimmed.starts_with("# ") || trimmed.starts_with("## ") || trimmed.starts_with("### ") {
                let heading = rest.trim_end_matches('#').trim();
                if glossary_ok(heading, false) && heading.split_whitespace().count() <= 2 {
                    out.push((heading.to_string(), 2));
                }
            }
        }
        for word in line.split_whitespace() {
            let w = trim_term(word);
            if glossary_ok(w, true) && w.chars().any(|c| c.is_ascii_alphabetic()) {
                if tech_token(w) {
                    out.push((w.to_string(), 2));
                } else if w.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                    // A single capital is weak evidence; a name repeated twice still counts.
                    out.push((w.to_string(), 1));
                }
            }
        }
    }
}

/// Glossary terms extracted from the loaded notes and documents: explicit code/bold/headings,
/// tech tokens with digits/symbols/camelCase, and names mentioned more than once.
fn auto_glossary(nodes: &[&Node]) -> Vec<String> {
    use std::collections::HashMap;
    let mut terms: HashMap<String, (String, usize, u32)> = HashMap::new();
    let mut order = 0usize;
    for node in nodes {
        let mut texts: Vec<&str> = vec![node.notes.as_str()];
        texts.extend(node.files.iter().map(|(_, t)| t.as_str()));
        for text in texts {
            let mut found = Vec::new();
            push_auto_terms(text, &mut found);
            for (term, weight) in found {
                let key = term.to_lowercase();
                let e = terms.entry(key).or_insert_with(|| {
                    order += 1;
                    (term.clone(), order, 0)
                });
                e.2 = e.2.saturating_add(u32::from(weight));
                // A heading or code spelling beats a lowercase prose mention seen earlier.
                if !e.0.chars().any(char::is_uppercase) && term.chars().any(char::is_uppercase) {
                    e.0 = term;
                }
            }
        }
    }
    let mut ranked: Vec<(String, usize, u32)> = terms.into_values().filter(|(t, _, score)| *score >= 2 || tech_token(t)).collect();
    ranked.sort_by(|a, b| b.2.cmp(&a.2).then(a.1.cmp(&b.1)));
    ranked.into_iter().take(80).map(|(t, _, _)| t).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(p: &Path, s: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, s).unwrap();
    }

    #[test]
    fn layers_in_order_with_previous_calls() {
        let root = tempfile::tempdir().unwrap();
        let r = root.path();
        write(&r.join("profile/context.md"), "Бэкенд на Go, 6 лет.");
        write(&r.join("profile/meta.json"), r#"{"glossary":["Go","Kafka"]}"#);
        let folder = r.join("folders/yandex");
        write(&folder.join("meta.json"), r#"{"title":"Яндекс","glossary":["YDB","kafka"]}"#);
        write(&folder.join("files/vacancy.md"), "Senior Go в Маркет.");
        write(&folder.join("files/logo.png"), "x");
        write(&folder.join("calls/2026-11-01-1000-hr/summary.md"), "HR: спросили про зарплату.");
        write(&folder.join("calls/2026-11-03-1000-tech/summary.md"), "Тех: шардирование.");
        write(&folder.join("calls/2026-11-09-1000-final/summary.md"), "из будущего");
        let call = folder.join("calls/2026-11-05-1200-sys");
        write(&call.join("meta.json"), r#"{"title":"Системный дизайн","stage":"system_design"}"#);
        write(&call.join("context.md"), "Интервьюер: Анна.");

        let a = assemble(&r.join("profile"), Some(&call), "старый userContext", &["Redis".into()]);
        let pos = |s: &str| a.text.find(s).unwrap_or_else(|| panic!("{s} missing in\n{}", a.text));
        assert!(pos("<about_user>") < pos("<company name=\"Яндекс\">"));
        assert!(pos("Senior Go") < pos("<previous_calls>"));
        assert!(pos("Тех: шардирование") < pos("HR: спросили"), "newest earlier call first");
        assert!(!a.text.contains("из будущего"), "later calls stay out");
        assert!(pos("<previous_calls>") < pos("<this_call title=\"Системный дизайн\" stage=\"system_design\">"));
        assert!(pos("System design interview: clarify") < pos("Интервьюер: Анна."));
        assert!(!a.text.contains("старый userContext"));
        assert!(!a.text.contains("logo.png"));
        assert_eq!(a.glossary, vec!["YDB", "kafka", "Go", "Redis"]);
        assert_eq!((a.title.as_str(), a.folder.as_str()), ("Системный дизайн", "Яндекс"));
        assert!(
            a.body.contains("<about_user>") && a.body.contains("Бэкенд на Go") && a.body.contains("<previous_calls>") && a.body.contains("Интервьюер: Анна.")
        );
        assert!(!a.body.contains("Senior Go"), "files stay out of body: they are the searched corpus");
        assert!(a.corpus.iter().any(|c| c.name == "vacancy.md" && c.source == "company" && c.text.contains("Senior Go в Маркет")));
    }

    #[test]
    fn no_profile_uses_fallback_and_no_call() {
        let root = tempfile::tempdir().unwrap();
        let a = assemble(&root.path().join("profile"), None, "I write Go.", &[]);
        assert_eq!(a.text, "<about_user>\nI write Go.\n</about_user>\n\n");
        assert!(assemble(&root.path().join("profile"), None, "", &[]).text.is_empty());
    }

    #[test]
    fn budgets_cut_and_warn() {
        let big = "строка текста\n".repeat(20_000); // ~94k tokens, over DOC_TOKENS
        let (c, t) = cut(&big, 1_000);
        assert!(t && tokens(&c) <= 1_020 && c.ends_with("символов]"));
        let root = tempfile::tempdir().unwrap();
        let p = root.path().join("profile");
        for i in 0..6 {
            write(&p.join(format!("files/doc{i}.txt")), &big);
        }
        let a = assemble(&p, None, "", &[]);
        assert!(a.tokens() <= TOTAL_TOKENS + 200);
        assert!(a.parts.iter().filter(|p| p.truncated).count() >= 4);
        assert!(a.warnings.iter().any(|w| w.contains("не поместилось")));
    }

    #[test]
    fn pdf_cache_kept_when_newer() {
        let root = tempfile::tempdir().unwrap();
        let pdf = root.path().join("files/cv.pdf");
        write(&pdf, "not a real pdf");
        // A hand-written extraction newer than the PDF wins; the broken PDF is never parsed.
        std::thread::sleep(std::time::Duration::from_millis(20));
        write(&pdf_cache(&pdf), "Исправленный текст резюме");
        assert_eq!(pdf_text(&pdf).unwrap(), "Исправленный текст резюме");
        std::fs::remove_file(pdf_cache(&pdf)).unwrap();
        assert!(pdf_text(&pdf).is_err());
    }

    #[test]
    fn folder_of_call() {
        assert_eq!(folder_of(Path::new("/d/folders/x/calls/c")), Some(Path::new("/d/folders/x")));
        assert_eq!(folder_of(Path::new("/d/elsewhere/c")), None);
    }

    #[test]
    fn call_notes_survive_long_notes_and_previous_calls_in_body() {
        let root = tempfile::tempdir().unwrap();
        let big = "строка текста\n".repeat(20_000);
        write(&root.path().join("profile/context.md"), &big);
        let folder = root.path().join("folders/big");
        write(&folder.join("context.md"), &big);
        write(&folder.join("calls/2026-01-01-1000-old/summary.md"), &big);
        let call = folder.join("calls/2026-12-15-1200-call");
        write(&call.join("context.md"), "Интервьюер: Анна.");
        let a = assemble(&root.path().join("profile"), Some(&call), "", &[]);
        assert!(a.body.contains("<this_call title=\"2026-12-15-1200-call\">\nИнтервьюер: Анна."));
        assert!(a.text.contains("<this_call title=\"2026-12-15-1200-call\">\nИнтервьюер: Анна."));
    }

    #[test]
    fn key_changes_when_a_skipped_file_changes() {
        let root = tempfile::tempdir().unwrap();
        let p = root.path().join("profile");
        let big = "строка текста\n".repeat(20_000); // ~94k tokens
        for i in 0..4 {
            write(&p.join(format!("files/doc{i}.txt")), &big);
        }
        let a = assemble(&p, None, "", &[]);
        assert!(a.skipped > 0, "four 94k documents must skip something");
        write(&p.join("files/doc3.txt"), "другой текст");
        let b = assemble(&p, None, "", &[]);
        assert_ne!(a.key, b.key);
    }

    #[test]
    fn isolated_call_uses_only_the_call_and_its_folder() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("profile");
        write(&profile.join("context.md"), "Секрет профиля");
        write(&profile.join("files/profile.md"), "Профильный файл");
        write(&profile.join("meta.json"), r#"{"glossary":["ProfileTerm"]}"#);
        let folder = root.path().join("folders/exam");
        write(&folder.join("context.md"), "Материалы предмета");
        write(&folder.join("files/course.md"), "Курс: Active Record");
        write(&folder.join("meta.json"), r#"{"title":"Спиапс","glossary":["FolderTerm"]}"#);
        write(&folder.join("calls/2026-01-01-1000-old/summary.md"), "Старый звонок");
        let call = folder.join("calls/2026-12-15-1200-new");
        write(&call.join("context.md"), "Вопрос теста");
        write(&call.join("meta.json"), r#"{"title":"Тест","isolated":true,"glossary":["CallTerm"]}"#);
        let a = assemble(&profile, Some(&call), "Старый userContext", &["BaseTerm".into()]);
        assert!(!a.text.contains("about_user") && !a.text.contains("Секрет профиля") && !a.text.contains("Профильный файл"));
        assert!(!a.text.contains("previous_calls") && !a.text.contains("Старый звонок"));
        assert!(a.text.contains("<company name=\"Спиапс\">") && a.text.contains("Материалы предмета") && a.text.contains("Курс: Active Record"));
        assert!(a.text.contains("<this_call title=\"Тест\">") && a.text.contains("Вопрос теста"));
        assert_eq!(a.glossary, vec!["CallTerm", "FolderTerm"]);
        assert!(!a.body.contains("Секрет профиля") && a.body.contains("Вопрос теста"));
        assert!(a.corpus.iter().all(|c| c.source != "profile"), "{:?}", a.corpus.iter().map(|c| &c.source).collect::<Vec<_>>());
    }

    #[test]
    fn notes_survive_a_folder_full_of_documents() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("folders/big");
        let call = folder.join("calls/2026-12-15-1200-call");
        write(&folder.join("context.md"), "Вакансия: Go.");
        write(&call.join("context.md"), "Интервьюер: Анна.");
        let big = "строка текста\n".repeat(20_000); // ~94k tokens
        for i in 0..6 {
            write(&folder.join(format!("files/doc{i}.txt")), &big);
        }
        let a = assemble(&root.path().join("profile"), Some(&call), "", &[]);
        assert!(a.text.contains("<company name=\"big\">\nВакансия: Go."), "{}", &a.text[..a.text.len().min(400)]);
        assert!(a.text.contains("<this_call title=\"2026-12-15-1200-call\">\nИнтервьюер: Анна."));
        assert!(a.tokens() <= TOTAL_TOKENS + 200);
        assert!(!a.warnings.iter().any(|w| w.contains("заметки не поместились")), "{:?}", a.warnings);
    }

    #[test]
    fn files_load_recursively_and_skip_the_text_cache() {
        let root = tempfile::tempdir().unwrap();
        let p = root.path().join("profile");
        write(&p.join("files/a/b/deep.md"), "глубокий текст");
        write(&p.join("files/a/.text/deep.md.txt"), "кэш");
        write(&p.join("files/top.txt"), "верх");
        let a = assemble(&p, None, "", &[]);
        assert!(a.corpus.iter().any(|c| c.name == "a/b/deep.md" && c.text == "глубокий текст"));
        assert!(a.corpus.iter().any(|c| c.name == "top.txt"));
        assert!(!a.corpus.iter().any(|c| c.name.contains(".text")), "the extraction cache is not a document");
    }

    #[test]
    fn glossary_layers_show_where_terms_come_from() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("profile");
        write(&profile.join("context.md"), "Profile note. `AutoTerm` mention.\n");
        write(&profile.join("meta.json"), r#"{"glossary":["ProfileTerm","Shared"]}"#);
        let folder = root.path().join("folders/db");
        write(&folder.join("context.md"), "Folder note.\n");
        write(&folder.join("meta.json"), r#"{"title":"DB","glossary":["FolderTerm","Shared"]}"#);
        let call = folder.join("calls/c1");
        write(&call.join("context.md"), "Call note.\n");
        write(&call.join("meta.json"), r#"{"title":"C","glossary":["CallTerm"]}"#);
        write(&folder.join("files/a.md"), "PostgreSQL and Q2.\n");
        write(&call.join("files/b.md"), "Kafka.\n");
        let a = assemble(&profile, Some(&call), "", &["ConfigTerm".into()]);
        let part = |l: protocol::GlossaryLayer| match a.glossary_parts.iter().find(|p| p.layer == l) {
            Some(p) => p.terms.as_slice(),
            None => &[],
        };
        assert_eq!(part(protocol::GlossaryLayer::Call), ["CallTerm"]);
        assert_eq!(part(protocol::GlossaryLayer::Folder), ["FolderTerm", "Shared"], "Shared: folder declares it before profile");
        assert_eq!(part(protocol::GlossaryLayer::Profile), ["ProfileTerm"], "AutoTerm is mined, not declared: it lands in the auto layer");
        assert_eq!(part(protocol::GlossaryLayer::Config), ["ConfigTerm"]);
        assert_eq!(part(protocol::GlossaryLayer::Auto), ["AutoTerm", "PostgreSQL", "Q2"]);
    }

    #[test]
    fn exam_mode_is_isolated_and_has_its_own_focus() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("profile");
        write(&profile.join("context.md"), "Секрет профиля");
        write(&profile.join("meta.json"), r#"{"glossary":["ProfileTerm"]}"#);
        let folder = root.path().join("folders/subject");
        write(&folder.join("context.md"), "Материалы предмета");
        write(&folder.join("meta.json"), r#"{"title":"Базы данных"}"#);
        write(&folder.join("calls/2026-01-01-1000-old/summary.md"), "Старый звонок");
        let call = folder.join("calls/2026-12-15-1200-exam");
        write(&call.join("context.md"), "Вопрос теста");
        write(&call.join("meta.json"), r#"{"title":"Экзамен","mode":"exam","stage":"hr"}"#);
        let a = assemble(&profile, Some(&call), "Старый userContext", &["BaseTerm".into()]);
        assert!(!a.text.contains("Секрет профиля") && !a.text.contains("Старый звонок") && !a.text.contains("about_user"));
        assert!(a.text.contains("<company name=\"Базы данных\">") && a.text.contains("Вопрос теста"));
        assert!(a.text.contains("<this_call title=\"Экзамен\" mode=\"exam\">"), "{}", a.text);
        assert!(a.text.contains("Exam / online test:"), "{}", a.text);
        assert!(!a.text.contains("HR screen"), "interview stage must not leak into an exam");
        assert_eq!(a.glossary, Vec::<String>::new());
        let interview = a.key;
        write(&call.join("meta.json"), r#"{"title":"Экзамен","mode":"interview","stage":"hr"}"#);
        let b = assemble(&profile, Some(&call), "Старый userContext", &["BaseTerm".into()]);
        assert_ne!(interview, b.key);
        assert!(b.text.contains("<about_user>") && b.text.contains("stage=\"hr\""), "{}", b.text);
    }

    #[test]
    fn auto_glossary_collects_terms_from_materials() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("folders/db");
        write(&folder.join("meta.json"), r#"{"title":"DB","glossary":["SQL"]}"#);
        write(&folder.join("context.md"), "redis и PostgreSQL, `Active Record` и **B-tree**.\n# Kafka\nKafka и Redis, Redis.\n# Kafka\n# Redis\n");
        write(&folder.join("files/notes.md"), "PostgreSQL и Q2. Обычный текст про the и this.\n");
        write(&folder.join("files/other.md"), "p95 и IDEF0.\n");
        let call = folder.join("calls/2026-12-15-1200-call");
        write(&call.join("meta.json"), r#"{"title":"Звонок"}"#);
        let a = assemble(&root.path().join("profile"), Some(&call), "", &[]);
        assert!(a.glossary.contains(&"SQL".into()));
        for term in ["PostgreSQL", "Active Record", "B-tree", "Kafka", "Redis", "Q2", "p95", "IDEF0"] {
            assert!(a.glossary.iter().any(|g| g == term), "{term} missing from {:?}", a.glossary);
        }
        assert!(!a.glossary.iter().any(|g| g.eq_ignore_ascii_case("the")));
    }
}
