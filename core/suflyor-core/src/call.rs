//! The open call: its context goes into the prompt and the whisper glossary, its transcript and
//! answers are appended to `transcript.jsonl` / `answers.jsonl`, and closing it writes `summary.md`.
//! With no call open only the profile context is used and nothing is saved.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, LazyLock};

use anyhow::{Result, bail};
use protocol::{Event, Tier, Trigger};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::answer::Answerer;
use crate::config::Config;
use crate::{FinalSegment, Shared};
use crate::{brief, context};

/// One finished answer of one tier, as saved in `answers.jsonl`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnswerRecord {
    /// Unique in the call; ratings in `feedback.jsonl` refer to it. Records written before ids
    /// existed have none and are known by their row (`row-<n>`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    /// The live turn when it was written. Turn ids restart with the core, so not unique in the file.
    pub turn: u64,
    pub tier: Tier,
    pub trigger: Trigger,
    pub question: String,
    #[serde(default)]
    pub q_t: Option<u64>,
    pub model: String,
    pub text: String,
    /// Screenshot of this turn in `shots/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shot: Option<String>,
    /// The user's rating: 1 good, -1 bad. Read from `feedback.jsonl`; older versions wrote it here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback: Option<i8>,
}

/// The saved answer ids of each live turn of the open call (a quick and a full one, usually).
pub type AnswerIds = HashMap<u64, Vec<String>>;

/// One rating in `feedback.jsonl`; the last line for an id wins, `value: null` clears it.
#[derive(Serialize, Deserialize)]
struct Rating {
    id: String,
    value: Option<i8>,
}

const TRANSCRIPT: &str = "transcript.jsonl";
const ANSWERS: &str = "answers.jsonl";
const FEEDBACK: &str = "feedback.jsonl";
const METRICS: &str = "metrics.jsonl";
const SUMMARY: &str = "summary.md";
/// Left in a call that was open at quit: its summary is written at the next start.
const SUMMARY_PENDING: &str = ".summary-pending";

/// Disk writes of the open call, serialized on one thread: the STT worker, the answer tiers and
/// the command loop never wait for a synced drive or a slow disk.
enum WriteOp {
    Append {
        path: PathBuf,
        data: Vec<u8>,
        create_dirs: bool,
    },
    /// Barrier for reads: everything queued before it is on disk when it lands.
    Sync(Sender<()>),
}

static WRITER: LazyLock<Sender<WriteOp>> = LazyLock::new(|| {
    let (tx, rx) = mpsc::channel::<WriteOp>();
    std::thread::Builder::new()
        .name("call-writer".into())
        .spawn(move || {
            for op in rx {
                match op {
                    WriteOp::Append { path, data, create_dirs } => {
                        if let Err(e) = write_now(&path, &data, create_dirs) {
                            warn!("write {}: {e:#}", path.display());
                        }
                    }
                    WriteOp::Sync(done) => {
                        let _ = done.send(());
                    }
                }
            }
        })
        .expect("call writer thread");
    tx
});

fn write_now(path: &Path, data: &[u8], create_dirs: bool) -> anyhow::Result<()> {
    if create_dirs && let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::OpenOptions::new().create(true).append(true).open(path)?.write_all(data)?;
    anyhow::Ok(())
}

fn enqueue(path: PathBuf, data: Vec<u8>, create_dirs: bool) {
    if let Err(mpsc::SendError(op)) = WRITER.send(WriteOp::Append { path, data, create_dirs })
        && let WriteOp::Append { path, data, create_dirs } = op
        && let Err(e) = write_now(&path, &data, create_dirs)
    {
        warn!("write {}: {e:#}", path.display());
    }
}

/// Waits until every queued write has landed (before reading a call's files or on shutdown).
pub fn flush() {
    let (tx, rx) = mpsc::channel();
    let _ = WRITER.send(WriteOp::Sync(tx));
    let _ = rx.recv();
}

/// Best-effort flush for the panic hook: a dying process must not hang on a stuck writer.
pub(crate) fn flush_timeout(timeout: std::time::Duration) {
    let (tx, rx) = mpsc::channel();
    let _ = WRITER.send(WriteOp::Sync(tx));
    let _ = rx.recv_timeout(timeout);
}

fn append(file: &Path, v: &impl Serialize) {
    match serde_json::to_vec(v) {
        Ok(mut line) => {
            line.push(b'\n');
            enqueue(file.to_path_buf(), line, false);
        }
        Err(e) => {
            warn!("append {}: {e:#}", file.display());
        }
    }
}

/// Lines that fail to parse (a torn last line after a crash) are skipped. A missing final newline
/// is added, so the next append starts a line of its own.
fn read_jsonl<T: DeserializeOwned>(file: &Path) -> Vec<T> {
    lines(file).iter().filter_map(|l| serde_json::from_str(l).map_err(|e| warn!("{}: {e}", file.display())).ok()).collect()
}

/// Non-empty lines of a jsonl file (see `read_jsonl` for the missing newline).
fn lines(file: &Path) -> Vec<String> {
    flush();
    let Ok(s) = std::fs::read_to_string(file) else { return Vec::new() };
    if !s.is_empty() && !s.ends_with('\n') {
        enqueue(file.to_path_buf(), b"\n".to_vec(), false);
        flush();
    }
    s.lines().filter(|l| !l.trim().is_empty()).map(str::to_string).collect()
}

/// The saved transcript of a call.
pub fn read_transcript(dir: &Path) -> Vec<FinalSegment> {
    read_jsonl(&dir.join(TRANSCRIPT))
}

pub fn save_final(shared: &Shared, seg: &FinalSegment) {
    // The call path is cloned under the lock: no lock is held over disk I/O.
    let dir = shared.call.lock().unwrap().clone();
    if let Some(dir) = dir {
        append(&dir.join(TRANSCRIPT), seg);
    }
}

/// One latency sample of a call, as saved in `metrics.jsonl` (the `metrics` events).
#[derive(Debug, Serialize, Deserialize)]
pub struct Metric {
    pub t: u64,
    pub name: String,
    pub ms: f64,
}

pub fn save_metric(shared: &Shared, name: &str, ms: f64) {
    let dir = shared.call.lock().unwrap().clone();
    if let Some(dir) = dir {
        append(&dir.join(METRICS), &Metric { t: crate::now_ms(), name: name.into(), ms });
    }
}

/// `(name, count, p50, p90)` of every metric saved in `dirs`, by name (nearest-rank percentiles).
pub fn metric_report(dirs: &[PathBuf]) -> Vec<(String, usize, f64, f64)> {
    let mut by_name: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    for m in dirs.iter().flat_map(|d| read_jsonl::<Metric>(&d.join(METRICS))) {
        by_name.entry(m.name).or_default().push(m.ms);
    }
    by_name
        .into_iter()
        .map(|(name, mut v)| {
            v.sort_by(f64::total_cmp);
            let at = |p: f64| v[((p * v.len() as f64).ceil() as usize).clamp(1, v.len()) - 1];
            let (p50, p90) = (at(0.5), at(0.9));
            (name, v.len(), p50, p90)
        })
        .collect()
}

/// Saves the turn's screenshot in the call it was asked in; returns its file name.
pub fn save_shot(call: Option<&Path>, turn: u64, image: &[u8]) -> Option<String> {
    let dir = call?.join("shots");
    let name = format!("{}-{turn}.{}", crate::now_ms(), crate::screen::EXTENSION);
    enqueue(dir.join(&name), image.to_vec(), true);
    Some(name)
}

/// Saves an answer only while `call` is still the open call: an answer finishing after a call
/// switch or close must not land in the next call's file.
pub fn save_answer_to(shared: &Shared, call: Option<&Path>, mut rec: AnswerRecord) -> bool {
    let Some(dir) = call else { return false };
    if shared.call.lock().unwrap().as_deref() != Some(dir) {
        info!("answer {} dropped: call changed", rec.turn);
        return false;
    }
    rec.id = format!("{}-{}-{}", crate::now_ms(), rec.turn, rec.tier.as_str());
    shared.answer_ids.lock().unwrap().entry(rec.turn).or_default().push(rec.id.clone());
    append(&dir.join(ANSWERS), &rec);
    true
}

#[cfg(test)]
pub fn save_answer(shared: &Shared, rec: AnswerRecord) {
    let dir = shared.call.lock().unwrap().clone();
    save_answer_to(shared, dir.as_deref(), rec);
}

/// The saved answers of a call with their ratings applied; records without an id get their row's.
pub fn read_answers(dir: &Path) -> Vec<AnswerRecord> {
    let mut ratings: HashMap<String, Option<i8>> = HashMap::new();
    for r in read_jsonl::<Rating>(&dir.join(FEEDBACK)) {
        ratings.insert(r.id, r.value);
    }
    lines(&dir.join(ANSWERS))
        .iter()
        .enumerate()
        .filter_map(|(row, l)| {
            let mut r: AnswerRecord = serde_json::from_str(l).ok()?;
            if r.id.is_empty() {
                r.id = format!("row-{row}");
            }
            if let Some(v) = ratings.get(&r.id) {
                r.feedback = *v;
            }
            Some(r)
        })
        .collect()
}

/// Saves the rating of live turn `turn` for its answers in the open call.
pub fn set_feedback(shared: &Shared, turn: u64, value: Option<i8>) {
    let Some(dir) = shared.call.lock().unwrap().clone() else { return };
    let Some(ids) = shared.answer_ids.lock().unwrap().get(&turn).cloned() else {
        warn!("feedback: no saved answer of turn {turn}");
        return;
    };
    for id in ids {
        append(&dir.join(FEEDBACK), &Rating { id, value });
    }
    info!("feedback {value:?} on turn {turn}");
}

/// Assembles the context of `dir` (or the profile alone), hands it to the answerer and the STT
/// glossary, and tells the UI. A large context gets its brief for the quick tier (`brief.rs`):
/// from `brief.md` when it is current, else made in the background while the quick tier reads the
/// whole context.
pub fn apply(cfg: &Config, shared: &Arc<Shared>, dir: Option<&Path>) {
    let answerer = shared.answerer();
    // A brief still being made is for the context this call replaces: stop paying for it.
    let old = shared.brief_task.lock().unwrap().take();
    if let Some(old) = old {
        old.abort();
    }
    // A stale `build_brief` past its last await must not apply: the key goes stale synchronously.
    answerer.invalidate_context();
    let mut a = context::assemble(&cfg.profile_dir(), dir, &cfg.user_context, &cfg.glossary);
    for w in &a.warnings {
        warn!("context: {w}");
    }
    info!("context: {} tokens, glossary: {}", a.tokens(), a.glossary.join(", "));
    shared.glossary.write().unwrap().clone_from(&a.glossary);
    let large = brief::stands_in(&a, answerer.has_quick());
    let mut ev = Event::Call {
        dir: dir.map(|d| d.display().to_string()),
        title: a.title.clone(),
        folder: a.folder.clone(),
        tokens: a.tokens(),
        parts: a.parts.clone(),
        warnings: a.warnings.clone(),
    };
    let place = dir.map_or_else(|| cfg.profile_dir(), Path::to_path_buf);
    let searchable = brief::searchable(&a, answerer.has_quick());
    let key = a.key.clone();
    let cached = brief::cached(&place, &key);
    // A current brief is part of the systems below: a large context gets the brief in place of the
    // files (the notes stay verbatim), a small one keeps everything and lends only the prepared answers.
    let (full, quick) = brief::systems(&a, cached.as_deref(), answerer.has_quick());
    // The corpus is searched per question (`rag`) when a brief stands in for the files, and also
    // when some documents were skipped by the context budget (they are absent from the prompt).
    *shared.corpus.write().unwrap() = if searchable { rag::Index::build(std::mem::take(&mut a.corpus)) } else { rag::Index::default() };
    if let Some(p) = cached.as_deref().and_then(brief::prepared) {
        add_part(&mut ev, PREPARED_PART, p);
    }
    let call_open = dir.is_some();
    // The quick tier reads the whole context while it is small, else its brief: a current one, or
    // the whole context until a new one is built.
    answerer.reconfigure(&key, &full, &quick, call_open);
    if large {
        add_brief_part(&mut ev, cached.as_deref().unwrap_or(""), cached.is_none());
    }
    let _ = shared.events.send(ev.clone());
    if !large || cached.is_some() {
        return;
    }
    info!("brief: building for {}", place.display());
    let task = tokio::spawn(build_brief(shared.clone(), answerer, place, key, a.text, a.body.clone(), ev));
    *shared.brief_task.lock().unwrap() = Some(task.abort_handle());
}

/// Makes and saves the brief of `text`, then switches both tiers to it (unless the context changed meanwhile).
async fn build_brief(shared: Arc<Shared>, answerer: Answerer, place: PathBuf, key: String, text: String, body: String, mut ev: Event) {
    let started = std::time::Instant::now();
    match answerer.brief(&text).await {
        Ok(b) if !b.is_empty() => {
            if let Err(e) = brief::store(&place, &key, &b) {
                warn!("brief: cannot save in {}: {e}", place.display());
            }
            info!("brief: {} tokens in {} ms", context::tokens(&b), started.elapsed().as_millis());
            if answerer.set_brief(&key, &body, &b) {
                add_brief_part(&mut ev, &b, false);
                let _ = shared.events.send(ev);
            }
        }
        Ok(_) => {
            warn!("brief: empty reply");
            if answerer.is_context(&key) {
                brief_failed(&shared, ev, "Досье не собралось: пустой ответ модели");
            }
        }
        Err(e) => {
            warn!("brief: {e:#}");
            if answerer.is_context(&key) {
                brief_failed(&shared, ev, &format!("Досье не собралось: {e:#}"));
                let _ = shared.events.send(Event::Error { message: format!("досье: {e:#}"), kind: Some(crate::llm::error_kind(&e)) });
            }
        }
    }
}

/// A failed brief stops looking like it is still building: the UI shows what went wrong.
fn brief_failed(shared: &Shared, mut ev: Event, message: &str) {
    if let Event::Call { warnings, .. } = &mut ev {
        warnings.retain(|w| w != BRIEF_BUILDING);
        warnings.push(message.to_string());
    }
    let _ = shared.events.send(ev);
}

/// The «Досье» row of the UI's context breakdown; `building` adds the note that it is on its way.
fn add_brief_part(ev: &mut Event, brief: &str, building: bool) {
    add_part(ev, BRIEF_PART, brief);
    if let Event::Call { warnings, .. } = ev {
        warnings.retain(|w| w != BRIEF_BUILDING);
        if building {
            warnings.push(BRIEF_BUILDING.into());
        }
    }
}

/// Adds (or replaces) the row `name` of the context breakdown.
fn add_part(ev: &mut Event, name: &str, text: &str) {
    if let Event::Call { parts, .. } = ev {
        parts.retain(|p| p.name != name);
        parts.push(protocol::ContextPart { name: name.into(), tokens: context::tokens(text), truncated: false });
    }
}

const BRIEF_PART: &str = "Досье для быстрой подсказки (brief.md)";
const PREPARED_PART: &str = "Заготовки ответов из досье (полная подсказка)";
const BRIEF_BUILDING: &str = "Досье собирается, пока быстрая подсказка читает весь контекст";

pub fn open(cfg: &Config, shared: &Arc<Shared>, dir: &Path) -> Result<()> {
    if !dir.is_dir() {
        bail!("no call directory {}", dir.display());
    }
    let was_open = shared.call.lock().unwrap().is_some();
    // Another call still open: it ends here, with its summary, as if «Завершить звонок» was pressed.
    // Taken out of the lock first: the STT worker must stop appending to its transcript before the
    // summary reads it. The new dir goes in at once: a final landing in the setup below must not
    // find no call at all and be lost.
    let prev = {
        let mut l = shared.call.lock().unwrap();
        let p = l.take().filter(|p| *p != dir);
        *l = Some(dir.to_path_buf());
        p
    };
    if let Some(prev) = prev {
        info!("call {} replaced: writing its summary", prev.display());
        summarize(cfg, shared, prev);
    }
    let unsaved = if was_open { Vec::new() } else { shared.transcript.lock().unwrap().clone() };
    let segs = adopt(dir, unsaved);
    let answers = read_answers(dir);
    let _ = std::fs::remove_file(dir.join(SUMMARY_PENDING)); // it is open again: it ends the normal way
    shared.answer_ids.lock().unwrap().clear();
    shared.transcript.lock().unwrap().clone_from(&segs);
    Answerer::forget_notes(shared);
    shared.answerer().reset_auto();
    // The `call` event goes first: the UI clears its windows when the call changes.
    apply(cfg, shared, Some(dir));
    info!("call opened: {} ({} segments, {} answers)", dir.display(), segs.len(), answers.len());
    for s in segs {
        let _ = shared.events.send(Event::Final { speaker: s.speaker, t: s.t_ms, text: s.text, question: false });
    }
    replay(shared, answers);
    Ok(())
}

/// The transcript a call opens with. A new call started mid-conversation keeps what was said
/// before it (`unsaved`: the transcript in memory while no call was open), written into its file.
fn adopt(dir: &Path, unsaved: Vec<FinalSegment>) -> Vec<FinalSegment> {
    let saved: Vec<FinalSegment> = read_jsonl(&dir.join(TRANSCRIPT));
    if !saved.is_empty() || unsaved.is_empty() {
        return saved;
    }
    info!("call {}: keeping {} segments said before it started", dir.display(), unsaved.len());
    for s in &unsaved {
        append(&dir.join(TRANSCRIPT), s);
    }
    unsaved
}

/// Saved answers as answer events, under fresh ids, turns kept together. A saved turn id comes back
/// in a later session of the same call, so a turn also ends where its quick and full pair is complete.
fn replay(shared: &Shared, answers: Vec<AnswerRecord>) {
    let answerer = shared.answerer();
    let mut turns: BTreeMap<u64, (u64, Vec<Tier>)> = BTreeMap::new();
    for r in answers {
        let entry = turns.entry(r.turn).or_insert_with(|| (answerer.next_id(), Vec::new()));
        if entry.1.contains(&r.tier) {
            *entry = (answerer.next_id(), Vec::new());
        }
        entry.1.push(r.tier);
        let turn = entry.0;
        shared.answer_ids.lock().unwrap().entry(turn).or_default().push(r.id);
        let id = answerer.next_id();
        let ev = &shared.events;
        let _ = ev.send(Event::AnswerStart { id, turn, trigger: r.trigger, question: r.question, q_t: r.q_t, tier: r.tier });
        let _ = ev.send(Event::AnswerDelta { id, text: r.text });
        let _ = ev.send(Event::AnswerEnd { id, error: None, kind: None, feedback: r.feedback });
    }
}

pub fn reload(cfg: &Config, shared: &Arc<Shared>) {
    let dir = shared.call.lock().unwrap().clone();
    apply(cfg, shared, dir.as_deref());
}

/// Stops saving, goes back to the profile context and writes the summary in the background.
pub fn close(cfg: &Config, shared: &Arc<Shared>) {
    let Some(dir) = shared.call.lock().unwrap().take() else { return };
    shared.answer_ids.lock().unwrap().clear();
    // The finished call's transcript must not be adopted by the next call opened without a UI clear.
    shared.transcript.lock().unwrap().clear();
    Answerer::forget_notes(shared);
    shared.answerer().reset_auto();
    apply(cfg, shared, None);
    summarize(cfg, shared, dir);
}

/// Writes `summary.md` of a call in the background, from its saved files: «Очистить» empties only the
/// transcript in memory, and a call closed in an earlier session («Повторить итог») has none.
pub fn summarize(cfg: &Config, shared: &Arc<Shared>, dir: PathBuf) {
    // Until the task finishes, the marker has the next start redo the summary: the app can quit
    // while it runs, and a spawned task does not survive that. An empty or missing transcript has
    // nothing to redo.
    if std::fs::metadata(dir.join(TRANSCRIPT)).is_ok_and(|m| m.len() > 0) {
        let _ = std::fs::write(dir.join(SUMMARY_PENDING), "");
    }
    let (cfg, shared) = (cfg.clone(), shared.clone());
    tokio::spawn(async move {
        // Reading the context and the call's files can be slow (PDF extraction): off the command loop.
        let prep_dir = dir.clone();
        let prep = tokio::task::spawn_blocking(move || {
            // The summary sees the call's own context (who they are, the vacancy), not just the profile.
            let context = context::assemble(&cfg.profile_dir(), Some(&prep_dir), &cfg.user_context, &cfg.glossary).text;
            let segs: Vec<FinalSegment> = read_jsonl(&prep_dir.join(TRANSCRIPT));
            let hints = read_answers(&prep_dir);
            (context, segs, hints)
        })
        .await;
        let r = match prep {
            Ok((context, segs, hints)) if !segs.is_empty() => {
                shared.answerer().summarize(&context, &segs, &hints).await.and_then(|s| Ok(std::fs::write(dir.join(SUMMARY), s + "\n")?))
            }
            Ok(_) => Err(anyhow::anyhow!("транскрипт пуст")),
            Err(e) => Err(anyhow::anyhow!("summary preparation failed: {e}")),
        };
        // Tried once: a failure is shown, and «Повторить итог» tries again.
        let _ = std::fs::remove_file(dir.join(SUMMARY_PENDING));
        if let Err(e) = &r {
            warn!("summary of {}: {e:#}", dir.display());
        }
        let _ = shared.events.send(Event::Summary { dir: dir.display().to_string(), ok: r.is_ok(), error: r.err().map(|e| format!("{e:#}")) });
    });
}

/// At quit: the open call gets its summary at the next start (`pending_summaries`) instead of
/// holding up the quit for the full model.
pub fn defer_summary(shared: &Shared) {
    // Taken before the file is read: the lock is not held over disk I/O.
    let dir = shared.call.lock().unwrap().take();
    if let Some(dir) = dir.filter(|d| !lines(&d.join(TRANSCRIPT)).is_empty()) {
        match std::fs::write(dir.join(SUMMARY_PENDING), "") {
            Ok(()) => info!("call {} left open: summary at the next start", dir.display()),
            Err(e) => warn!("{}: {e}", dir.join(SUMMARY_PENDING).display()),
        }
    }
}

/// Calls left open at an earlier quit (`<dataDir>/folders/*/calls/*/.summary-pending`).
pub fn pending_summaries(cfg: &Config) -> Vec<PathBuf> {
    call_dirs(cfg).into_iter().filter(|c| c.join(SUMMARY_PENDING).exists()).collect()
}

/// Subdirectories of `d`, sorted by name.
pub fn sorted_subdirs(d: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(d).map_or_else(|_| Default::default(), |rd| rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect());
    dirs.sort();
    dirs
}

/// Every call directory: `<dataDir>/folders/<folder>/calls/<call>`.
pub fn call_dirs(cfg: &Config) -> Vec<PathBuf> {
    sorted_subdirs(&cfg.path(&cfg.data_dir).join("folders")).into_iter().flat_map(|f| sorted_subdirs(&f.join("calls"))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::Speaker;

    #[test]
    fn metric_report_gives_nearest_rank_percentiles_per_name() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        for (i, ms) in (1..=10).map(|i| (i, i as f64 * 100.0)) {
            let dir = if i % 2 == 0 { a.path() } else { b.path() };
            append(&dir.join(METRICS), &Metric { t: i, name: "question_to_first_token_quick".into(), ms });
        }
        append(&a.path().join(METRICS), &Metric { t: 0, name: "stt_load".into(), ms: 3000.0 });
        let r = metric_report(&[a.path().to_path_buf(), b.path().to_path_buf()]);
        assert_eq!(r, vec![("question_to_first_token_quick".into(), 10, 500.0, 900.0), ("stt_load".into(), 1, 3000.0, 3000.0)]);
    }

    #[test]
    fn jsonl_round_trip_skips_torn_line() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join(TRANSCRIPT);
        let a = FinalSegment { speaker: Speaker::Them, t_ms: 5, end_ms: 9, text: "Почему Go?".into() };
        let b = FinalSegment { speaker: Speaker::Me, t_ms: 10, end_ms: 12, text: "Скорость.".into() };
        append(&f, &a);
        append(&f, &b);
        flush();
        std::fs::OpenOptions::new().append(true).open(&f).unwrap().write_all(b"{\"speaker\":\"me\",\"t_").unwrap();
        let back: Vec<FinalSegment> = read_jsonl(&f);
        assert_eq!(back.len(), 2);
        assert_eq!((back[0].t_ms, back[1].text.as_str()), (5, "Скорость."));
        append(&f, &a);
        assert_eq!(read_jsonl::<FinalSegment>(&f).len(), 3, "an append after a torn line stays readable");

        let r = AnswerRecord {
            id: "x".into(),
            turn: 1,
            tier: Tier::Full,
            trigger: Trigger::Auto,
            question: "q".into(),
            q_t: Some(5),
            model: "m".into(),
            text: "**a**".into(),
            shot: None,
            feedback: None,
        };
        append(&dir.path().join(ANSWERS), &r);
        assert_eq!(read_jsonl::<AnswerRecord>(&dir.path().join(ANSWERS)), vec![r]);
        assert!(read_jsonl::<AnswerRecord>(&dir.path().join("missing.jsonl")).is_empty());
    }

    #[test]
    fn feedback_lands_on_the_answers_of_its_turn() {
        let dir = tempfile::tempdir().unwrap();
        let (shared, _rx) = Shared::for_test();
        *shared.call.lock().unwrap() = Some(dir.path().to_path_buf());
        let rec = |turn: u64, tier: Tier| AnswerRecord {
            id: String::new(),
            turn,
            tier,
            trigger: Trigger::Auto,
            question: "q".into(),
            q_t: None,
            model: "m".into(),
            text: "a".into(),
            shot: None,
            feedback: None,
        };
        // An earlier version: no id, the rating inline. Its session used turn 1 too.
        let old = AnswerRecord { feedback: Some(1), ..rec(1, Tier::Full) };
        append(&dir.path().join(ANSWERS), &old);
        flush();
        std::fs::OpenOptions::new().append(true).open(dir.path().join(ANSWERS)).unwrap().write_all(b"{torn\n").unwrap();
        save_answer(&shared, rec(1, Tier::Quick));
        save_answer(&shared, rec(1, Tier::Full));
        set_feedback(&shared, 1, Some(-1));
        let got: Vec<(String, Option<i8>)> = read_answers(dir.path()).into_iter().map(|r| (r.id, r.feedback)).collect();
        assert_eq!(got.len(), 3);
        assert_eq!(got[0], ("row-0".to_string(), Some(1)), "the old rating stays, the old record gets its row id");
        assert!(got[1..].iter().all(|(id, f)| !id.is_empty() && *f == Some(-1)), "only this session's turn 1: {got:?}");
        set_feedback(&shared, 1, None);
        assert!(read_answers(dir.path())[1..].iter().all(|r| r.feedback.is_none()));
        assert!(std::fs::read_to_string(dir.path().join(ANSWERS)).unwrap().contains("{torn"), "a broken line is kept");
    }

    #[test]
    fn a_new_call_keeps_what_was_said_before_it() {
        let dir = tempfile::tempdir().unwrap();
        let seg = |t: u64, text: &str| FinalSegment { speaker: Speaker::Them, t_ms: t, end_ms: t + 1, text: text.into() };
        assert!(adopt(dir.path(), Vec::new()).is_empty());
        let got = adopt(dir.path(), vec![seg(1, "Привет"), seg(5, "Расскажите о себе")]);
        assert_eq!(got.len(), 2);
        assert_eq!(read_jsonl::<FinalSegment>(&dir.path().join(TRANSCRIPT)).len(), 2, "written to the call");
        // A call that already has a transcript (resumed) keeps its own, unmixed.
        let got = adopt(dir.path(), vec![seg(9, "Чужое")]);
        assert_eq!(got.iter().map(|s| s.t_ms).collect::<Vec<_>>(), vec![1, 5]);
    }

    #[tokio::test]
    async fn an_empty_call_summary_leaves_no_pending_marker() {
        let data = tempfile::tempdir().unwrap();
        let call = data.path().join("c1");
        std::fs::create_dir_all(&call).unwrap();
        let (shared, mut rx) = Shared::for_test();
        let cfg = Config { data_dir: data.path().display().to_string(), ..Config::default() };
        summarize(&cfg, &shared, call.clone());
        let (_, ok, error) = until_summary(&mut rx, &call).await;
        assert!(!ok && error.contains("пуст"), "{error}");
        assert!(!call.join(SUMMARY_PENDING).exists(), "an empty call must not be retried at the next start");
    }

    #[test]
    fn an_open_call_is_summarized_at_the_next_start() {
        let data = tempfile::tempdir().unwrap();
        let call = data.path().join("folders").join("acme").join("calls").join("c1");
        std::fs::create_dir_all(&call).unwrap();
        let cfg = Config { data_dir: data.path().display().to_string(), ..Config::default() };
        let (shared, _rx) = Shared::for_test();
        *shared.call.lock().unwrap() = Some(call.clone());
        defer_summary(&shared);
        assert!(pending_summaries(&cfg).is_empty(), "nothing said in the call: nothing to summarize");
        append(&call.join(TRANSCRIPT), &FinalSegment { speaker: Speaker::Them, t_ms: 1, end_ms: 2, text: "Привет".into() });
        *shared.call.lock().unwrap() = Some(call.clone());
        defer_summary(&shared);
        assert_eq!(pending_summaries(&cfg), vec![call]);
        assert!(shared.call.lock().unwrap().is_none());
    }

    /// Events until the `Summary` of `dir` (the summary runs in the background).
    async fn until_summary(rx: &mut tokio::sync::mpsc::UnboundedReceiver<Event>, dir: &Path) -> (Vec<Event>, bool, String) {
        let mut seen = vec![];
        loop {
            let ev = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv()).await.expect("no summary").unwrap();
            if let Event::Summary { dir: d, ok, error } = &ev
                && *d == dir.display().to_string()
            {
                return (seen, *ok, error.clone().unwrap_or_default());
            }
            seen.push(ev);
        }
    }

    #[tokio::test]
    async fn open_replays_the_call_and_switching_or_closing_summarizes_it() {
        let data = tempfile::tempdir().unwrap();
        let calls = data.path().join("folders").join("acme").join("calls");
        let (c1, c2) = (calls.join("c1"), calls.join("c2"));
        std::fs::create_dir_all(&c1).unwrap();
        std::fs::create_dir_all(&c2).unwrap();
        let seg = |t: u64, text: &str| FinalSegment { speaker: Speaker::Them, t_ms: t, end_ms: t + 1, text: text.into() };
        append(&c1.join(TRANSCRIPT), &seg(1, "Привет"));
        append(&c1.join(TRANSCRIPT), &seg(5, "Что такое горутина?"));
        let rec = |tier: Tier, text: &str| AnswerRecord {
            id: format!("{text}-id"),
            turn: 5,
            tier,
            trigger: Trigger::Auto,
            question: "Что такое горутина?".into(),
            q_t: Some(5),
            model: "m".into(),
            text: text.into(),
            shot: None,
            feedback: None,
        };
        // Turn 5 of one session (quick and full), then turn 5 of a later session: two turns on screen.
        for (tier, text) in [(Tier::Quick, "a"), (Tier::Full, "b"), (Tier::Quick, "c")] {
            append(&c1.join(ANSWERS), &rec(tier, text));
        }
        std::fs::write(c1.join(SUMMARY_PENDING), "").unwrap();

        // No model to summarize with: the summary fails, and says so.
        let mut cfg = Config { data_dir: data.path().display().to_string(), ..Config::default() };
        cfg.llm.backend = crate::config::Backend::ClaudeCode;
        cfg.claude_code.command = vec!["suflyor-test-no-such-claude".into()];
        let (shared, mut rx) = Shared::for_test();
        shared.transcript.lock().unwrap().push(seg(0, "сказано до звонка"));
        *shared.answerer.write().unwrap() = Some(Answerer::start(&cfg, shared.clone(), "", ""));

        open(&cfg, &shared, &c1).unwrap();
        assert!(!c1.join(SUMMARY_PENDING).exists(), "open again: it ends the normal way");
        assert_eq!(shared.transcript.lock().unwrap().iter().map(|s| s.t_ms).collect::<Vec<_>>(), vec![1, 5], "the call's own transcript");
        let mut evs = vec![];
        while let Ok(e) = rx.try_recv() {
            evs.push(e);
        }
        assert!(matches!(&evs[0], Event::Call { dir: Some(d), .. } if *d == c1.display().to_string()), "the call event goes first");
        assert_eq!(evs.iter().filter(|e| matches!(e, Event::Final { .. })).count(), 2);
        let turns: Vec<u64> = evs.iter().filter_map(|e| if let Event::AnswerStart { turn, .. } = e { Some(*turn) } else { None }).collect();
        assert_eq!(turns.len(), 3);
        assert!(turns[0] == turns[1] && turns[1] != turns[2], "quick and full share a turn, a repeated tier starts one: {turns:?}");

        // Another call replaces this one: its summary is written, the new one starts empty.
        open(&cfg, &shared, &c2).unwrap();
        let (_, ok, error) = until_summary(&mut rx, &c1).await;
        assert!(!ok && error.contains("suflyor-test-no-such-claude"), "{error}");
        assert!(shared.transcript.lock().unwrap().is_empty(), "the old call's transcript does not carry over");

        close(&cfg, &shared);
        let (seen, ok, error) = until_summary(&mut rx, &c2).await;
        assert!(seen.iter().any(|e| matches!(e, Event::Call { dir: None, .. })), "back to the profile context");
        assert!(!ok && error.contains("пуст"), "{error}");
        assert!(shared.call.lock().unwrap().is_none());
        assert!(shared.transcript.lock().unwrap().is_empty(), "closing clears the transcript so a new call cannot adopt it");
        shared.answerer().stop();
    }
}
