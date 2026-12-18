//! Single STT worker: owns the whisper model (one GPU context, one state per
//! speaker) and turns utterances into final transcript segments.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use protocol::{Event, Speaker, SttState};
use stt::{DecodeOptions, ModelOptions, State, Whisper};
use tracing::{debug, error, info, warn};
use vad::Utterance;

use crate::Shared;
use crate::config::Config;

pub struct Job {
    pub speaker: Speaker,
    pub utt: Utterance,
    /// Epoch ms of the utterance start.
    pub t_ms: u64,
    /// Wall-clock instant of the last speech sample (for latency metrics).
    pub speech_end: Instant,
    pub queued: Instant,
    /// Decode ahead of the confirmed end of speech; the result is kept until the final arrives.
    pub speculative: bool,
    /// Utterance still in progress: decoded fast for live text, never stored.
    pub partial: bool,
}

/// Two-lane queue: "them" is served before "me" (the question matters more than our own speech).
#[derive(Default)]
pub struct SttQueue {
    lanes: Mutex<Lanes>,
    cv: Condvar,
    /// Non-zero aborts the partial being decoded: a final (the question) must not wait up to 1 s for it.
    abort: AtomicI32,
    /// Non-zero aborts an idle GPU keep-warm decode as soon as any job arrives.
    warm_abort: AtomicI32,
}

/// What the worker got from a timed wait.
pub(crate) enum Wait {
    Job(Job),
    Idle,
    Closed,
}

#[derive(Default)]
struct Lanes {
    them: VecDeque<Job>,
    me: VecDeque<Job>,
    closed: bool,
}

impl SttQueue {
    pub fn push(&self, job: Job) {
        let mut l = self.lanes.lock().unwrap();
        self.warm_abort.store(1, Ordering::Relaxed);
        let lane = match job.speaker {
            Speaker::Them => &mut l.them,
            Speaker::Me => &mut l.me,
        };
        // Only the newest partial matters; any real job supersedes pending speculative/partial ones.
        if job.partial {
            lane.retain(|j| !j.partial);
        } else {
            lane.retain(|j| !j.speculative && !j.partial);
        }
        if !job.partial {
            self.abort.store(1, Ordering::Relaxed);
        }
        lane.push_back(job);
        self.cv.notify_one();
    }

    pub fn close(&self) {
        self.lanes.lock().unwrap().closed = true;
        self.cv.notify_all();
    }

    pub(crate) fn pop(&self) -> Option<Job> {
        let mut l = self.lanes.lock().unwrap();
        loop {
            // Finals and speculative decodes first ("them" before "me"), partials only when idle.
            let Lanes { them, me, closed } = &mut *l;
            for want_partial in [false, true] {
                for lane in [&mut *them, &mut *me] {
                    if let Some(i) = lane.iter().position(|j| j.partial == want_partial) {
                        // Under the lock: a final pushed after this pop aborts the partial, one before it was served first.
                        self.abort.store(0, Ordering::Relaxed);
                        return lane.remove(i);
                    }
                }
            }
            if *closed {
                return None;
            }
            l = self.cv.wait(l).unwrap();
        }
    }

    /// `pop` that gives up after `timeout` when no job comes, for the worker's idle keep-warm.
    pub(crate) fn pop_timeout(&self, timeout: std::time::Duration) -> Wait {
        let deadline = std::time::Instant::now() + timeout;
        let mut l = self.lanes.lock().unwrap();
        loop {
            let Lanes { them, me, closed } = &mut *l;
            for want_partial in [false, true] {
                for lane in [&mut *them, &mut *me] {
                    if let Some(i) = lane.iter().position(|j| j.partial == want_partial)
                        && let Some(job) = lane.remove(i)
                    {
                        self.abort.store(0, Ordering::Relaxed);
                        return Wait::Job(job);
                    }
                }
            }
            if *closed {
                return Wait::Closed;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return Wait::Idle;
            }
            let (guard, _) = self.cv.wait_timeout(l, deadline - now).unwrap();
            l = guard;
        }
    }

    /// The abort flag for an idle GPU warm decode, if the queue is empty and open. Cleared under
    /// the lanes lock, so a job pushed after this is seen by the abort callback.
    pub(crate) fn begin_warm(&self) -> Option<&AtomicI32> {
        let l = self.lanes.lock().unwrap();
        if l.closed || !l.them.is_empty() || !l.me.is_empty() {
            return None;
        }
        self.warm_abort.store(0, Ordering::Relaxed);
        Some(&self.warm_abort)
    }
}

pub fn spawn(cfg: &Config, shared: Arc<Shared>, queue: Arc<SttQueue>) -> std::io::Result<JoinHandle<()>> {
    let cfg = cfg.clone();
    std::thread::Builder::new().name("stt".into()).spawn(move || {
        if let Err(e) = run(&cfg, &shared, &queue) {
            error!("stt worker: {e:#}");
            shared.update_status(|s| s.stt = SttState::Error { message: format!("{e:#}") });
            // Drain so producers never block on a dead worker.
            while queue.pop().is_some() {}
        }
    })
}

/// Milliseconds of `samples` at 16 kHz.
fn ms_of(samples: u64) -> u64 {
    samples * 1000 / u64::from(audio::SAMPLE_RATE)
}

fn run(cfg: &Config, shared: &Shared, queue: &SttQueue) -> anyhow::Result<()> {
    let mut w = Worker::load(cfg, shared)?;
    let keep_warm = cfg.stt.keep_warm_secs;
    if keep_warm == 0 {
        while let Some(job) = queue.pop() {
            w.handle(job, queue);
        }
        return Ok(());
    }
    loop {
        match queue.pop_timeout(std::time::Duration::from_secs(u64::from(keep_warm))) {
            Wait::Job(job) => w.handle(job, queue),
            Wait::Idle => w.keep_warm(queue),
            Wait::Closed => break,
        }
    }
    Ok(())
}

/// ((utterance t, len), text or None if dropped, decode ms) of a speculative decode.
type Speculative = ((u64, usize), Option<String>, f64, Option<String>);

/// The whisper states and what the worker keeps between jobs. Per-speaker arrays use `Speaker::idx`.
struct Worker<'a> {
    cfg: &'a Config,
    shared: &'a Shared,
    states: [State; 2],
    base: DecodeOptions,
    /// The text of each speaker's last final (whisper prompt context).
    last_text: [String; 2],
    /// (utterance t, text) of each speaker's last partial shown, for the stable/tail split.
    last_partial: [(u64, String); 2],
    /// When the last "them" partial was shown: an older one is not live speech the mic could echo.
    them_partial_at: Option<Instant>,
    /// Epoch ms up to which each speaker's audio is finalized; older partials are stale. Epoch ms, not
    /// stream samples: a restarted capture counts samples from 0 again, epoch ms keep growing.
    finalized_upto: [u64; 2],
    /// Each speaker's last speculative decode.
    spec: [Option<Speculative>; 2],
    /// Language whisper detected on the last full decode. With `language: auto`, partials and short
    /// clips reuse it: detection on short audio guesses wrong (Russian came out as Japanese).
    lang: Option<String>,
    /// The call path `lang`/`last_text` belong to: opening another call starts clean.
    call: Option<std::path::PathBuf>,
    /// End-of-turn model, taken out while a read runs on its own thread.
    eot: Option<eot::Eot>,
}

impl<'a> Worker<'a> {
    fn load(cfg: &'a Config, shared: &'a Shared) -> anyhow::Result<Self> {
        shared.update_status(|s| s.stt = SttState::Loading);
        let t = Instant::now();
        // Load the small EOT model on its own thread: its startup hides behind the whisper model load.
        if cfg.stt.eot.enabled && !(0.0..=1.0).contains(&cfg.stt.eot.threshold) {
            warn!("stt.eot.threshold {} outside [0, 1], clamped at use", cfg.stt.eot.threshold);
        }
        let eot_load = cfg.stt.eot.enabled.then(|| {
            let path = cfg.path(&cfg.stt.eot.model);
            std::thread::spawn(move || crate::panics::tolerate(std::panic::AssertUnwindSafe(|| eot::Eot::load(&path))).ok())
        });
        let (model, base) = load_model(cfg)?;
        let mut states: [State; 2] = [model.new_state()?, model.new_state()?];
        // Warm-up: first decode initializes CUDA kernels (~100+ ms extra).
        for st in &mut states {
            st.transcribe(&vec![0.0; 16_000], &base, None)?;
        }
        let load_ms = t.elapsed().as_secs_f64() * 1000.0;
        info!("whisper ready in {load_ms:.0} ms");
        let _ = shared.events.send(Event::Metrics { name: "stt_load".into(), ms: load_ms });
        let eot = match eot_load.map(std::thread::JoinHandle::join) {
            Some(Ok(Some(Ok(e)))) => {
                info!("eot ready: {}", cfg.stt.eot.model);
                Some(e)
            }
            Some(Ok(Some(Err(e)))) => {
                warn!("eot disabled, model failed to load: {e:#}");
                None
            }
            Some(Ok(None)) => {
                warn!("eot disabled, model load panicked");
                None
            }
            Some(Err(_)) => {
                warn!("eot disabled, model load thread panicked");
                None
            }
            None => None,
        };
        shared.update_status(|s| s.stt = SttState::Ready { gpu: cfg.stt.use_gpu });
        Ok(Worker {
            cfg,
            shared,
            states,
            base,
            last_text: Default::default(),
            last_partial: Default::default(),
            them_partial_at: None,
            finalized_upto: [0, 0],
            spec: Default::default(),
            lang: None,
            call: None,
            eot,
        })
    }

    fn handle(&mut self, job: Job, queue: &SttQueue) {
        let idx = job.speaker.idx();
        if job.partial && job.t_ms < self.finalized_upto[idx] {
            return;
        }
        let key = (job.t_ms, job.utt.samples.len());
        let end_ms = job.t_ms + ms_of(job.utt.speech_end_sample - job.utt.start_sample);
        let wait_ms = job.queued.elapsed().as_secs_f64() * 1000.0;
        let (speaker, partial, speculative, speech_end) = (job.speaker, job.partial, job.speculative, job.speech_end);
        // The end-of-turn read (~60 ms on CPU) runs while whisper decodes (~0.5 s on GPU). Only
        // confirmed mode with auto-detect consumes the probability: speculative answers at every
        // pause without it, and with auto off `Early` is ignored. The model stays loaded otherwise.
        let (auto, mode, translate) = {
            let s = self.shared.status.lock().unwrap();
            (s.auto, s.answer_mode, s.translate)
        };
        let eot_run = (job.speculative && !job.partial && speaker == Speaker::Them && auto && mode == protocol::AnswerMode::Confirmed)
            .then(|| {
                // tolerate: a panic here must disable the read, not end the core (`panics.rs`).
                // The result goes through a channel: a wedged ORT read must not join() forever.
                self.eot.take().map(|mut e| {
                    let samples = job.utt.samples.clone();
                    let (tx, rx) = std::sync::mpsc::channel();
                    std::thread::spawn(move || {
                        let r = crate::panics::tolerate(std::panic::AssertUnwindSafe(move || {
                            let p = e.prob(&samples);
                            (e, p)
                        }));
                        let _ = tx.send(r);
                    });
                    rx
                })
            })
            .flatten();
        // Read per job: opening a call swaps the glossary without reloading whisper.
        let glossary = self.shared.glossary.read().unwrap().clone();
        let (raw, decode_ms, lang) = self.decode_job(job, key, queue, &glossary.join(", "));
        let eot_prob = match eot_run {
            Some(rx) => match rx.recv_timeout(std::time::Duration::from_secs(2)) {
                // A failed read (ORT error) keeps the model: only this probability is lost.
                Ok(Ok((e, r))) => {
                    self.eot = Some(e);
                    r.ok()
                }
                // A panic unwound through tolerate, taking the model with it: no reads until restart.
                Ok(Err(_)) => {
                    warn!("eot read panicked, disabled");
                    None
                }
                // A wedged read takes the model with it: no reads until restart.
                Err(_) => {
                    warn!("eot read timed out, disabled");
                    None
                }
            },
            None => None,
        };
        let text = raw.as_deref().and_then(|t| textproc::clean(t, &glossary));
        if partial || speculative {
            if speculative {
                self.spec[idx] = Some((key, raw, decode_ms, lang));
            }
            if let Some(text) = text {
                // A speculative "them" decode feeds auto-detect (before on_live touches echo state).
                if !partial
                    && speaker == Speaker::Them
                    && let Some(a) = self.shared.try_answerer()
                {
                    a.on_them_early(crate::FinalSegment { speaker, t_ms: key.0, end_ms, text: text.clone() }, eot_prob);
                }
                self.on_live(speaker, key.0, text, partial, decode_ms);
            }
            return;
        }
        if let Some(l) = lang.as_deref()
            && text.as_ref().is_some_and(|t| t.split_whitespace().count() >= 3)
            && !l.is_empty()
        {
            self.lang = Some(l.to_string());
        }
        self.finalized_upto[idx] = key.0 + ms_of(key.1 as u64);
        if text.is_none() {
            info!("[{}] dropped: {raw:?}", speaker.as_str());
        }
        let Some(text) = self.send_final(speaker, key.0, text) else { return };
        let end_to_final = speech_end.elapsed().as_secs_f64() * 1000.0;
        for (name, ms) in [("stt_decode", decode_ms), ("stt_queue_wait", wait_ms), ("speech_end_to_final", end_to_final)] {
            let _ = self.shared.events.send(Event::Metrics { name: name.into(), ms });
        }
        info!("[{}] {:.1}s audio, decode {decode_ms:.0} ms, end->final {end_to_final:.0} ms: {text}", speaker.as_str(), key.1 as f32 / 16000.0);
        self.store_final(speaker, key.0, end_ms, text, translate);
    }

    /// The job's raw text (None if dropped), decode ms, and whisper's language. A speculative decode
    /// at the first pause is reused when the confirmed end has the same audio.
    fn decode_job(&mut self, job: Job, key: (u64, usize), queue: &SttQueue, glossary: &str) -> (Option<String>, f64, Option<String>) {
        let call = self.shared.call.lock().unwrap().clone();
        if call != self.call {
            self.call = call;
            self.lang = None;
            self.last_text = Default::default();
            self.spec = Default::default();
        }
        let idx = job.speaker.idx();
        let cached = if job.partial { None } else { self.spec[idx].take().filter(|(k, ..)| !job.speculative && *k == key) };
        if let Some((_, text, ms, lang)) = cached {
            info!("[{}] speculative decode reused", job.speaker.as_str());
            return (text, ms, lang);
        }
        let t0 = Instant::now();
        // Short clips and noise misdetect the language (Russian came out as Japanese/Korean/English).
        // Once a substantial final set the language in `auto`, short decodes reuse it; partials always do.
        let short = job.utt.samples.len() < 2 * 16_000;
        let prompt_lang = self.base.language.as_deref().or(self.lang.as_deref());
        let last = if usable_prompt(&self.last_text[idx], prompt_lang) { self.last_text[idx].as_str() } else { "" };
        let mut opts = DecodeOptions { initial_prompt: whisper_prompt(glossary, last), ..self.base.clone() };
        if opts.language.is_none() && (job.partial || short) {
            opts.language.clone_from(&self.lang);
        }
        let abort = job.partial.then_some(&queue.abort);
        let out = decode(&mut self.states[idx], job.utt.samples, opts, abort, self.cfg.stt.no_speech_thold, job.speaker);
        let (text, lang) = out.map_or((None, None), |(text, lang)| (Some(text), Some(lang)));
        (text, t0.elapsed().as_secs_f64() * 1000.0, lang)
    }

    /// Keeps the CUDA context hot during a quiet open call: one second of silence on the GPU.
    /// Any queued job aborts it, so real speech never waits for a full warm decode.
    fn keep_warm(&mut self, queue: &SttQueue) {
        if !self.cfg.stt.use_gpu || self.shared.call.lock().unwrap().is_none() {
            return;
        }
        let Some(abort) = queue.begin_warm() else { return };
        let opts = DecodeOptions {
            language: Some("en".into()),
            initial_prompt: None,
            single_segment: true,
            temperature_inc: 0.0,
            timeout_ms: 1_000,
            ..self.base.clone()
        };
        let t = Instant::now();
        match self.states[Speaker::Them.idx()].transcribe(&[0.0; 16_000], &opts, Some(abort)) {
            Ok(_) => debug!("gpu keep-warm: {:.0} ms", t.elapsed().as_secs_f64() * 1000.0),
            Err(e) => debug!("gpu keep-warm aborted: {e:#}"),
        }
    }

    /// Live text in the UI for a partial or speculative decode.
    fn on_live(&mut self, speaker: Speaker, t: u64, text: String, partial: bool, decode_ms: f64) {
        let shared = self.shared;
        // Echo partials would flash the other side's words on our row until the final drops them.
        if speaker == Speaker::Me && is_echo(shared, t, &text, live_partial(&self.last_partial[1].1, self.them_partial_at)) {
            return;
        }
        // A speculative decode is the final unless speech resumes: show all of it as settled.
        let idx = speaker.idx();
        let prev = if partial { Some(&self.last_partial[idx]).filter(|(pt, _)| *pt == t).map_or("", |(_, s)| s) } else { text.as_str() };
        let (stable, tail) = textproc::split_stable(prev, &text);
        let _ = shared.events.send(Event::Partial { speaker, t, stable, tail });
        if partial {
            let _ = shared.events.send(Event::Metrics { name: "stt_partial".into(), ms: decode_ms });
        }
        if speaker == Speaker::Them {
            self.them_partial_at = Some(Instant::now());
        }
        self.last_partial[idx] = (t, text);
    }

    /// Sends the final (an empty one removes the row in the UI); returns its text unless empty.
    /// Without headphones the mic hears the speakers: "me" text that repeats recent "them" speech is dropped.
    fn send_final(&self, speaker: Speaker, t: u64, text: Option<String>) -> Option<String> {
        send_final(self.shared, &self.last_partial[Speaker::Me.idx()].1, self.them_partial_at, speaker, t, text)
    }

    /// Saves a final to the transcript and the call, and passes "them" speech on.
    fn store_final(&mut self, speaker: Speaker, t: u64, end_ms: u64, text: String, translate: bool) {
        let shared = self.shared;
        let seg = crate::FinalSegment { speaker, t_ms: t, end_ms, text: text.clone() };
        crate::call::save_final(shared, &seg);
        shared.transcript.lock().unwrap().push(seg);
        // The translator skips speech already in the user's language (the detected language, or the configured one).
        if speaker == Speaker::Them
            && translate
            && let Some(tr) = shared.translator()
        {
            tr.push(t, text.clone(), self.lang.as_deref().or(self.base.language.as_deref()));
        }
        self.last_text[speaker.idx()] = text;
        if speaker == Speaker::Them
            && let Some(a) = shared.try_answerer()
        {
            a.on_them_final();
        }
    }
}

/// Sends the final (an empty one removes the row in the UI); returns its text unless empty.
/// Without headphones the mic hears the speakers: "me" text that repeats recent "them" speech is dropped.
fn send_final(shared: &Shared, last_me_partial: &str, them_partial_at: Option<Instant>, speaker: Speaker, t: u64, mut text: Option<String>) -> Option<String> {
    if let (Speaker::Me, Some(tx)) = (speaker, &text)
        && is_echo(shared, t, tx, live_partial(last_me_partial, them_partial_at))
    {
        info!("[me] echo dropped: {tx}");
        text = None;
    }
    let text = text.unwrap_or_default();
    // Both speakers: the user may say the question aloud themselves when the recognition
    // missed the other side; the flag only lights it up, auto-answer stays "them"-only.
    let question = !text.is_empty() && textproc::worth_answering(&text);
    let _ = shared.events.send(Event::Final { speaker, t, text: text.clone(), question });
    Some(text).filter(|t| !t.is_empty())
}

/// A "them" partial younger than this can still be echoed by the mic.
const PARTIAL_ECHO_MS: u128 = 5_000;

/// The last "them" partial while it is recent, else "".
fn live_partial(text: &str, at: Option<Instant>) -> &str {
    if at.is_some_and(|at| at.elapsed().as_millis() < PARTIAL_ECHO_MS) { text } else { "" }
}

/// True when "me" text at `t` repeats "them" speech of the last 20 s (or their live partial).
fn is_echo(shared: &Shared, t: u64, text: &str, them_partial: &str) -> bool {
    // An empty `them_partial` (the common case) makes is_echo false by construction.
    if textproc::is_echo(text, them_partial) {
        return true;
    }
    let transcript = shared.transcript.lock().unwrap();
    transcript.iter().rev().take_while(|f| t.abs_diff(f.t_ms) < 20_000).any(|f| f.speaker == Speaker::Them && textproc::is_echo(text, &f.text))
}

/// Whisper initial prompt: the glossary (spelling) + the tail of the speaker's previous utterance (continuity).
fn whisper_prompt(glossary: &str, last: &str) -> Option<String> {
    let chars: Vec<char> = last.chars().collect();
    let tail: String = chars[chars.len().saturating_sub(200)..].iter().collect();
    match (glossary.is_empty(), tail.is_empty()) {
        (true, true) => None,
        (false, true) => Some(format!("{glossary}.")),
        (true, false) => Some(tail),
        (false, false) => Some(format!("{glossary}. {tail}")),
    }
}

/// Whether the previous final is safe as a continuity prompt: short wrong-language noise ("Bye.",
/// "No.") must not bias the next decode, and a pinned language keeps only text in its script.
fn usable_prompt(last: &str, lang: Option<&str>) -> bool {
    let words = last.split_whitespace().count();
    if words < 2 {
        return false;
    }
    let cyrillic = last.chars().any(|c| ('\u{0400}'..='\u{04FF}').contains(&c));
    let latin = last.chars().any(|c| c.is_ascii_alphabetic());
    match lang {
        Some("ru") => cyrillic,
        Some("en") => words >= 3 && !cyrillic && latin,
        _ => false,
    }
}

// The Windows CPU/CUDA path has historically met the one-second partial budget.
// Metal initializes and schedules larger first encodes more slowly, while a partial
// still yields immediately when the final job sets its abort flag.
#[cfg(target_os = "macos")]
const MIN_DECODE_TIMEOUT_MS: u32 = 8_000;
#[cfg(not(target_os = "macos"))]
const MIN_DECODE_TIMEOUT_MS: u32 = 1_000;

fn decode_timeout_ms(partial: bool, samples: usize) -> u32 {
    if partial { MIN_DECODE_TIMEOUT_MS } else { MIN_DECODE_TIMEOUT_MS.max(1000 + samples as u32 / 160) }
}

/// One whisper decode: (confident segments joined, possibly empty; detected language). None on failure.
/// `abort`: given for partials only; a final arriving in the queue cancels them.
fn decode(
    state: &mut State,
    mut samples: Vec<f32>,
    opts: DecodeOptions,
    abort: Option<&AtomicI32>,
    no_speech_thold: f32,
    speaker: Speaker,
) -> Option<(String, String)> {
    let partial = abort.is_some();
    // whisper ignores < 1 s of audio; pad short utterances with silence.
    if samples.len() < 17_600 {
        samples.resize(17_600, 0.0);
    }
    let opts = if partial {
        // Partials: one segment, no temperature fallback. A shortened audio_ctx was tried and
        // loops on Russian ("-p-p-p...", 700+ ms), so the encoder keeps full context.
        DecodeOptions { timeout_ms: decode_timeout_ms(true, samples.len()), single_segment: true, temperature_inc: 0.0, ..opts }
    } else {
        // Keep enough headroom for a large model's first Metal encodes. The shim still
        // aborts an actual temperature-fallback loop so the queue keeps moving.
        DecodeOptions { timeout_ms: decode_timeout_ms(false, samples.len()), ..opts }
    };
    match state.transcribe(&samples, &opts, abort) {
        Ok(tr) => Some((
            tr.segments
                .iter()
                .filter(|s| !(s.no_speech_prob > no_speech_thold && s.avg_logprob < -1.0))
                .filter(|s| s.avg_logprob > -1.5)
                .map(|s| s.text.trim())
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>()
                .join(" "),
            tr.language,
        )),
        Err(_) if abort.is_some_and(|a| a.load(Ordering::Relaxed) != 0) => {
            debug!("[{}] partial aborted for a final", speaker.as_str());
            None
        }
        Err(e) => {
            warn!("transcribe {} ({:.1}s audio): {e:#}", speaker.as_str(), samples.len() as f32 / 16000.0);
            None
        }
    }
}

/// The whisper model and the worker's base decode options, shared by the worker and `transcribe`.
fn load_model(cfg: &Config) -> anyhow::Result<(Arc<Whisper>, DecodeOptions)> {
    let dll = cfg.path(&cfg.stt.dll);
    let model = Whisper::load(
        &dll,
        &cfg.path(&cfg.stt.model),
        &ModelOptions {
            cuda_dll: cuda_dll(cfg, &dll),
            vulkan_dll: vulkan_dll(cfg, &dll),
            use_gpu: cfg.stt.use_gpu,
            gpu_device: cfg.stt.gpu_device,
            flash_attn: cfg.stt.flash_attn,
            verbose: cfg.stt.verbose,
        },
    )?;
    let base = DecodeOptions {
        language: Some(cfg.language.clone()).filter(|l| !l.is_empty() && l != "auto"),
        threads: cfg.stt.threads,
        beam_size: cfg.stt.beam_size,
        temperature_inc: cfg.stt.temperature_inc,
        no_speech_thold: cfg.stt.no_speech_thold,
        audio_ctx: cfg.stt.audio_ctx,
        ..Default::default()
    };
    Ok((model, base))
}

/// One decode state with the worker's base options, warmed up: the `transcribe` subcommand.
pub(crate) fn load_transcriber(cfg: &Config) -> anyhow::Result<(State, DecodeOptions)> {
    let (model, base) = load_model(cfg)?;
    let mut state = model.new_state()?;
    // Warm-up: the first decode initializes CUDA kernels (~100+ ms extra).
    state.transcribe(&vec![0.0; 16_000], &base, None)?;
    Ok((state, base))
}

/// One JSON result line of the `transcribe` subcommand.
#[derive(serde::Serialize)]
pub(crate) struct TranscribeLine {
    pub file: String,
    /// Cleaned (raw with `--raw`) text; None = nothing usable recognized.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The language whisper used or detected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    /// Decode time, ms.
    pub ms: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// A wav file through the same final decode and cleanup as live speech.
pub(crate) fn transcribe_wav(state: &mut State, path: &Path, base: &DecodeOptions, glossary: &[String], raw: bool) -> TranscribeLine {
    let mut line = TranscribeLine { file: path.display().to_string(), text: None, lang: None, ms: 0.0, error: None };
    let samples = match wav_samples(path) {
        Ok(s) => s,
        Err(e) => {
            line.error = Some(format!("{e:#}"));
            return line;
        }
    };
    let t = Instant::now();
    let mut opts = base.clone();
    opts.initial_prompt = whisper_prompt(&glossary.join(", "), "");
    let (text, lang) = decode(state, samples, opts, None, base.no_speech_thold, Speaker::Them).map_or((None, None), |(t, lang)| (Some(t), Some(lang)));
    line.ms = t.elapsed().as_secs_f64() * 1000.0;
    line.lang = lang;
    line.text = text.and_then(|t| if raw { Some(t) } else { textproc::clean(&t, glossary) });
    line
}

/// 16 kHz mono f32 samples of a PCM wav file.
fn wav_samples(path: &Path) -> anyhow::Result<Vec<f32>> {
    let mut r = hound::WavReader::open(path)?;
    let spec = r.spec();
    if spec.sample_rate != audio::SAMPLE_RATE || spec.channels != 1 {
        anyhow::bail!("need a 16 kHz mono wav, got {} Hz, {} ch", spec.sample_rate, spec.channels);
    }
    let samples = r.samples::<i16>().map(|s| s.map(|v| f32::from(v) / 32_768.0)).collect::<Result<Vec<_>, _>>()?;
    Ok(samples)
}

/// The CUDA backend downloaded in Settings (`stt.cudaDir`), unless whisper.dll ships its own.
fn cuda_dll(cfg: &Config, whisper_dll: &std::path::Path) -> Option<std::path::PathBuf> {
    const CUDA_DLL: &str = "ggml-cuda.dll";
    let downloaded = cfg.path(&cfg.stt.cuda_dir).join(CUDA_DLL);
    (cfg.stt.use_gpu && !whisper_dll.parent()?.join(CUDA_DLL).exists() && downloaded.exists()).then_some(downloaded)
}

/// The Vulkan backend downloaded in Settings (`stt.vulkanDir`), unless whisper.dll ships its own.
fn vulkan_dll(cfg: &Config, whisper_dll: &std::path::Path) -> Option<std::path::PathBuf> {
    const VULKAN_DLL: &str = "ggml-vulkan.dll";
    let downloaded = cfg.path(&cfg.stt.vulkan_dir).join(VULKAN_DLL);
    (cfg.stt.use_gpu && !whisper_dll.parent()?.join(VULKAN_DLL).exists() && downloaded.exists()).then_some(downloaded)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(speaker: Speaker, partial: bool) -> Job {
        let now = Instant::now();
        Job {
            speaker,
            utt: Utterance { start_sample: 0, samples: vec![], speech_end_sample: 0, forced: false },
            t_ms: 0,
            speech_end: now,
            queued: now,
            speculative: false,
            partial,
        }
    }

    #[test]
    fn final_aborts_the_partial_in_progress() {
        let q = SttQueue::default();
        q.push(job(Speaker::Me, true));
        let p = q.pop().unwrap();
        assert!(p.partial);
        assert_eq!(q.abort.load(Ordering::Relaxed), 0, "a popped partial starts unaborted");
        q.push(job(Speaker::Me, true));
        assert_eq!(q.abort.load(Ordering::Relaxed), 0, "a newer partial does not abort");
        q.push(job(Speaker::Them, false));
        assert_eq!(q.abort.load(Ordering::Relaxed), 1, "a final aborts it");
        // The final is served before the waiting partial.
        assert!(!q.pop().unwrap().partial);
        assert!(q.pop().unwrap().partial);
    }

    #[test]
    fn idle_wait_times_out_or_closes_and_warm_aborts_on_a_job() {
        let q = SttQueue::default();
        assert_eq!(q.begin_warm().map(|a| a.load(Ordering::Relaxed)), Some(0), "empty queue warms");
        assert!(matches!(q.pop_timeout(std::time::Duration::from_millis(5)), Wait::Idle));
        q.push(job(Speaker::Them, true));
        assert_eq!(q.warm_abort.load(Ordering::Relaxed), 1, "a pushed job aborts a warm decode");
        assert!(q.begin_warm().is_none(), "a queued job blocks a new warm decode");
        assert!(matches!(q.pop_timeout(std::time::Duration::from_millis(50)), Wait::Job(_)));
        assert_eq!(q.begin_warm().map(|a| a.load(Ordering::Relaxed)), Some(0), "after the queue drains");
        q.close();
        assert!(matches!(q.pop_timeout(std::time::Duration::from_secs(1)), Wait::Closed));
        assert!(q.begin_warm().is_none(), "a closed queue does not warm");
    }

    #[test]
    fn decode_timeout_preserves_platform_budget_and_scales_with_final_audio() {
        assert_eq!(decode_timeout_ms(true, 16_000), MIN_DECODE_TIMEOUT_MS);
        assert_eq!(decode_timeout_ms(false, 16_000), MIN_DECODE_TIMEOUT_MS.max(1_100));
        assert_eq!(decode_timeout_ms(false, 20 * 60 * 16_000), 121_000);
        #[cfg(target_os = "macos")]
        assert_eq!(MIN_DECODE_TIMEOUT_MS, 8_000);
        #[cfg(not(target_os = "macos"))]
        assert_eq!(MIN_DECODE_TIMEOUT_MS, 1_000);
    }

    /// The Vulkan dll resolves beside whisper.dll first, else from the downloaded pack dir;
    /// no dll at all means None and the CPU backend.
    #[test]
    fn vulkan_dll_resolves_beside_whisper_then_the_downloaded_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = Config::default();
        let mut cfg = Config { base_dir: tmp.path().to_path_buf(), ..cfg };
        let whisper = tmp.path().join("whisper");
        std::fs::create_dir_all(&whisper).unwrap();
        let dll = whisper.join("whisper.dll");
        assert_eq!(vulkan_dll(&cfg, &dll), None, "nothing on disk: no explicit backend path");
        std::fs::create_dir_all(tmp.path().join("vulkan")).unwrap();
        let downloaded = tmp.path().join("vulkan/ggml-vulkan.dll");
        std::fs::write(&downloaded, b"x").unwrap();
        assert_eq!(vulkan_dll(&cfg, &dll), Some(downloaded), "the downloaded pack dir wins when whisper.dll ships none");
        cfg.stt.use_gpu = false;
        assert_eq!(vulkan_dll(&cfg, &dll), None, "use_gpu off: no backend path at all");
        cfg.stt.use_gpu = true;
        std::fs::write(whisper.join("ggml-vulkan.dll"), b"x").unwrap();
        assert_eq!(vulkan_dll(&cfg, &dll), None, "a bundled dll is found by load_all_from_path, no explicit path needed");
    }

    #[test]
    fn whisper_prompt_joins_glossary_and_the_last_words() {
        assert_eq!(whisper_prompt("", ""), None);
        assert_eq!(whisper_prompt("Go, gRPC", "").as_deref(), Some("Go, gRPC."));
        assert_eq!(whisper_prompt("", "привет").as_deref(), Some("привет"));
        assert_eq!(whisper_prompt("Go", "привет").as_deref(), Some("Go. привет"));
        let long = "я".repeat(250);
        assert_eq!(whisper_prompt("", &long).unwrap().chars().count(), 200, "only the tail, cut on a char boundary");
        assert!(!usable_prompt("Bye.", Some("ru")), "wrong-language noise is not a prompt");
        assert!(!usable_prompt("No.", Some("ru")));
        assert!(!usable_prompt("Спасибо.", Some("ru")), "one word is too little");
        assert!(usable_prompt("Расскажите про Active Record.", Some("ru")));
        assert!(!usable_prompt("Расскажите про Active Record.", Some("en")));
        assert!(usable_prompt("Active Record stores rows.", Some("en")));
        assert!(!usable_prompt("Bye. No.", Some("en")));
        assert!(!usable_prompt("Bye. No.", Some("ja")), "unknown langs never use a prompt");
        assert!(!usable_prompt("Добрый день, Егор.", None));
        assert!(!usable_prompt("Thank you.", None), "unknown language needs no continuity prompt yet");
    }

    #[test]
    fn vad_and_eot_share_one_ort_environment() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let vad_model = root.join("models/silero_vad.onnx");
        let eot_model = root.join("eot/smart-turn-v3.2-cpu.onnx");
        if !vad_model.exists() || !eot_model.exists() {
            return;
        }
        // Production starts the EOT load first; both sessions must share one ORT environment.
        let mut eot = eot::Eot::load(&eot_model).expect("eot load");
        let mut vad = vad::Silero::new(&vad_model).expect("vad loads beside eot");
        let p = vad.prob(&[0.0; vad::WINDOW]).expect("vad prob");
        assert!((0.0..=1.0).contains(&p));
        let q = eot.prob(&[0.0; 16_000]).expect("eot prob");
        assert!((0.0..=1.0).contains(&q));
    }

    #[test]
    fn me_question_final_carries_the_flag() {
        let (shared, mut rx) = Shared::for_test();
        send_final(&shared, "", None, Speaker::Me, 1_000, Some("Что такое горутина?".into()));
        let Some(Event::Final { speaker, question, text, .. }) = rx.try_recv().ok() else {
            panic!("no Final event");
        };
        assert_eq!(speaker, Speaker::Me);
        assert!(question, "a me question must carry the flag for the Ответить button");
        assert_eq!(text, "Что такое горутина?");
        // An echo-dropped me final keeps the flag off.
        shared.transcript.lock().unwrap().push(crate::FinalSegment {
            speaker: Speaker::Them,
            t_ms: 2_000,
            end_ms: 3_000,
            text: "Расскажите про свой последний проект".into(),
        });
        send_final(&shared, "", None, Speaker::Me, 2_100, Some("Расскажите про свой последний проект".into()));
        let Some(Event::Final { question, .. }) = rx.try_recv().ok() else {
            panic!("no Final event");
        };
        assert!(!question, "an empty (echo-dropped) final has no question flag");
    }

    #[test]
    fn echo_of_their_recent_speech_or_live_partial() {
        let (shared, _rx) = Shared::for_test();
        let them = |t_ms: u64, text: &str| crate::FinalSegment { speaker: Speaker::Them, t_ms, end_ms: t_ms + 1000, text: text.into() };
        shared.transcript.lock().unwrap().push(them(10_000, "Расскажите про свой последний проект"));
        assert!(is_echo(&shared, 12_000, "Расскажите про свой последний проект", ""));
        assert!(!is_echo(&shared, 40_000, "Расскажите про свой последний проект", ""), "older than 20 s: the user may repeat it");
        assert!(!is_echo(&shared, 12_000, "Я делал платёжный шлюз на Go", ""));
        assert!(is_echo(&shared, 40_000, "какой у вас опыт с кафкой", "Какой у вас опыт с Кафкой"), "their partial, not yet final");

        assert_eq!(live_partial("x", Some(Instant::now())), "x");
        assert_eq!(live_partial("x", None), "");
        let old = Instant::now().checked_sub(std::time::Duration::from_millis(PARTIAL_ECHO_MS as u64 + 1));
        if old.is_some() {
            assert_eq!(live_partial("x", old), "", "a stale partial is no longer echoed");
        }
    }
}
