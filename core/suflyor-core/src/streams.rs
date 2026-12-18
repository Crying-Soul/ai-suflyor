//! Per-speaker supervisor threads: keep a capture running (retrying on failure),
//! drain its ring buffer, publish signal levels, and optionally record WAV.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::Result;
use audio::{Capture, SAMPLE_RATE, Source};
use protocol::{CaptureState, CaptureStatus, Event, Speaker};
use tracing::{error, info, warn};
use vad::{Segmenter, SegmenterConfig, Silero, Utterance, VadEvent};

use crate::Shared;
use crate::config::Config;
use crate::stt_worker::{Job, SttQueue};

#[derive(Clone)]
struct VadSetup {
    model: PathBuf,
    seg: SegmenterConfig,
    partial_ms: usize,
}

const RETRY_DELAY: Duration = Duration::from_secs(3);
const LEVEL_WINDOW: usize = SAMPLE_RATE as usize / 10; // 100 ms
/// First live partial once the utterance (300 ms pre-roll included) is 0.8 s long: ~0.5 s of
/// speech is the least whisper turns into words; shorter gives empty or invented text.
const FIRST_PARTIAL: usize = SAMPLE_RATE as usize * 8 / 10;

pub struct StreamSet {
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl StreamSet {
    pub fn start(cfg: &Config, shared: &Arc<Shared>, queue: &Arc<SttQueue>, record_dir: Option<&Path>) -> Result<StreamSet> {
        let vad = VadSetup {
            model: cfg.path(&cfg.vad.model),
            seg: SegmenterConfig {
                threshold: cfg.vad.threshold,
                neg_threshold: cfg.vad.neg_threshold,
                min_silence_ms: cfg.vad.min_silence_ms,
                pre_roll_ms: cfg.vad.pre_roll_ms,
                min_speech_ms: cfg.vad.min_speech_ms,
                max_utterance_ms: cfg.vad.max_utterance_ms,
                early_silence_ms: cfg.vad.early_silence_ms,
                ..Default::default()
            },
            partial_ms: cfg.stt.partial_ms as usize,
        };
        let stop = Arc::new(AtomicBool::new(false));
        if let Some(d) = record_dir {
            std::fs::create_dir_all(d)?;
        }
        let stamp = timestamp();
        let mic_device = Some(cfg.audio.mic_device.clone()).filter(|d| !d.is_empty());
        let sources = [(Speaker::Me, Source::Mic { device: mic_device }), (Speaker::Them, Source::parse_them(&cfg.audio.them_source))];
        let mut threads = Vec::new();
        for (speaker, source) in sources {
            let wav = record_dir.map(|d| d.join(format!("{stamp}-{}.wav", speaker.as_str())));
            let (stop, shared, queue, mut vad) = (stop.clone(), shared.clone(), queue.clone(), vad.clone());
            if speaker == Speaker::Me {
                // Only the question is latency-critical; "me" speculation would compete for the GPU.
                vad.seg.early_silence_ms = 0;
            }
            threads.push(
                std::thread::Builder::new()
                    .name(format!("stream-{}", speaker.as_str()))
                    .spawn(move || supervise(&speaker, &source, &shared, &queue, &vad, wav.as_deref(), &stop))?,
            );
        }
        Ok(StreamSet { stop, threads })
    }

    pub fn stop(self) {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads {
            let _ = t.join();
        }
    }
}

fn set_capture_status(shared: &Shared, speaker: Speaker, st: CaptureStatus) {
    shared.update_status(|s| match speaker {
        Speaker::Me => s.me = st,
        Speaker::Them => s.them = st,
    });
}

fn supervise(speaker: &Speaker, source: &Source, shared: &Arc<Shared>, queue: &Arc<SttQueue>, vad: &VadSetup, wav: Option<&Path>, stop: &AtomicBool) {
    let mut writer = wav.and_then(|p| {
        let spec = hound::WavSpec { channels: 1, sample_rate: SAMPLE_RATE, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        match hound::WavWriter::create(p, spec) {
            Ok(w) => {
                info!("recording {} to {}", speaker.as_str(), p.display());
                Some(w)
            }
            Err(e) => {
                warn!("cannot create {}: {e}", p.display());
                None
            }
        }
    });

    while !stop.load(Ordering::Relaxed) {
        let capture = match audio::start(source.clone(), speaker.as_str()) {
            Ok(c) => c,
            Err(e) => {
                warn!("[{}] capture on failed, retry in {} s: {e:#}", speaker.as_str(), RETRY_DELAY.as_secs());
                set_capture_status(
                    shared,
                    *speaker,
                    CaptureStatus { state: CaptureState::Error, source: format!("{source:?}"), error: Some(format!("{e:#}")) },
                );
                sleep_unless_stopped(RETRY_DELAY, stop);
                continue;
            }
        };
        info!("[{}] capture on: {}", speaker.as_str(), capture.description);
        set_capture_status(shared, *speaker, CaptureStatus { state: CaptureState::Running, source: capture.description.clone(), error: None });
        let silero = match Silero::new(&vad.model) {
            Ok(s) => Some(s),
            Err(e) => {
                // Levels still work, but nothing gets transcribed: say so instead of showing "running".
                error!("VAD disabled for {}: {e:#}", speaker.as_str());
                let message = format!("VAD не загрузился, распознавание выключено: {e:#}");
                let _ = shared.events.send(Event::Error { message: message.clone(), kind: None });
                set_capture_status(shared, *speaker, CaptureStatus { state: CaptureState::Error, source: capture.description.clone(), error: Some(message) });
                None
            }
        };
        let ctx = Stream { speaker: *speaker, shared, queue, vad, stop };
        let failure = drain(&ctx, capture, silero, writer.as_mut());
        if !stop.load(Ordering::Relaxed) {
            if let Some(e) = &failure {
                let who = if *speaker == Speaker::Me { "микрофон" } else { "звук системы" };
                let _ = shared.events.send(Event::Error { message: format!("{who}: {e}, перезапускаю захват"), kind: None });
            }
            let error = failure.map_or_else(|| "capture stopped, restarting".into(), |e| format!("{e}, restarting"));
            warn!("[{}] capture off, retry in {} s: {error}", speaker.as_str(), RETRY_DELAY.as_secs());
            set_capture_status(shared, *speaker, CaptureStatus { state: CaptureState::Error, source: format!("{source:?}"), error: Some(error) });
            sleep_unless_stopped(RETRY_DELAY, stop);
        }
    }
    info!("[{}] capture off (shutdown)", speaker.as_str());
    if let Some(w) = writer {
        let _ = w.finalize();
    }
}

/// What one speaker's stream works with while a capture runs.
#[derive(Clone, Copy)]
struct Stream<'a> {
    speaker: Speaker,
    shared: &'a Shared,
    queue: &'a SttQueue,
    vad: &'a VadSetup,
    stop: &'a AtomicBool,
}

type WavWriter = hound::WavWriter<std::io::BufWriter<std::fs::File>>;

/// Runs until the capture or VAD fails or stop is requested. Returns why it stopped, if it failed.
fn drain(ctx: &Stream, mut capture: Capture, silero: Option<Silero>, mut writer: Option<&mut WavWriter>) -> Option<String> {
    let Stream { speaker, shared, queue, vad, stop } = *ctx;
    let (seg_cfg, partial_ms) = (&vad.seg, vad.partial_ms);
    // Timeline of this capture: sample index 0 = capture start.
    let epoch_ms = crate::now_ms();
    let mut segmenter = Segmenter::new(seg_cfg.clone());
    let mut events = Vec::new();
    let mut vad_ms = 0.0f64;
    let mut vad_windows = 0u32;
    let mut sum_sq = 0.0f64;
    let mut peak = 0.0f32;
    let mut count = 0usize;
    let mut last_flush = Instant::now();
    // (utterance start, its length at the last partial job).
    let mut partial_at: Option<(u64, usize)> = None;
    let mut silence: Vec<f32> = Vec::new();
    let mut vad_error: Option<String> = None;
    let mut silero = silero;

    while !stop.load(Ordering::Relaxed) && !capture.failed() {
        let n = capture.consumer.slots();
        if n == 0 {
            // The capture thread pushes every ≤ 20 ms; a short poll keeps VAD (and end-of-speech) latency low.
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        let Ok(chunk) = capture.consumer.read_chunk(n) else { continue };
        let muted = shared.muted[speaker.idx()].load(Ordering::Relaxed);
        // Muted: silence instead of skipping, so the sample timeline (utterance keys) stays true
        // and a phrase in progress ends the normal way.
        silence.clear();
        silence.resize(if muted { n } else { 0 }, 0.0);
        let (a, b) = if muted { (&silence[..], &[][..]) } else { chunk.as_slices() };

        if let Some(sil) = silero.as_mut() {
            let t = Instant::now();
            let pos_before = segmenter.position();
            let mut prob = |w: &[f32]| sil.prob(w);
            let res = segmenter.push(a, &mut prob, &mut events).and_then(|_| segmenter.push(b, &mut prob, &mut events));
            vad_ms += t.elapsed().as_secs_f64() * 1000.0;
            vad_windows += ((segmenter.position() - pos_before) / vad::WINDOW as u64) as u32;
            if let Err(e) = res {
                // The capture restarts with a fresh model; the utterance so far still goes out.
                error!("VAD failed for {}: {e:#}", speaker.as_str());
                vad_error = Some(format!("VAD: {e:#}"));
                break;
            }
            let pos = segmenter.position();
            emit(speaker, shared, queue, epoch_ms, pos, &mut events);
            // Live text: re-decode the utterance in progress every `partial_ms` of new audio.
            if partial_ms > 0
                && let Some((start, cur)) = segmenter.current()
            {
                let last = partial_at.filter(|(s, _)| *s == start).map_or(0, |(_, n)| n);
                // Each partial re-decodes the whole utterance: on long phrases space them out
                // (a fifth of the audio so far), or GPU work grows with the square of the length.
                let step = (partial_ms * 16).max(cur.len() / 5);
                if cur.len() >= FIRST_PARTIAL && cur.len() >= last + step {
                    partial_at = Some((start, cur.len()));
                    let now = Instant::now();
                    queue.push(Job {
                        speaker,
                        t_ms: epoch_ms + start / 16,
                        speech_end: now,
                        queued: now,
                        utt: Utterance { start_sample: start, samples: cur.to_vec(), speech_end_sample: pos, forced: false },
                        speculative: false,
                        partial: true,
                    });
                }
            }
            if vad_windows >= 300 {
                // ~10 s of audio: report average VAD cost per 32 ms window.
                let _ = shared.events.send(Event::Metrics { name: "vad_window".into(), ms: vad_ms / vad_windows as f64 });
                (vad_ms, vad_windows) = (0.0, 0);
            }
        }
        for &s in a.iter().chain(b.iter()) {
            sum_sq += (s as f64) * (s as f64);
            peak = peak.max(s.abs());
            count += 1;
            if count == LEVEL_WINDOW {
                let rms = (sum_sq / count as f64).sqrt() as f32;
                let _ = shared.events.send(Event::Level { speaker, rms, peak });
                (sum_sq, peak, count) = (0.0, 0.0, 0);
            }
            if let Some(w) = writer.as_deref_mut() {
                let _ = w.write_sample((s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16);
            }
        }
        chunk.commit_all();

        if last_flush.elapsed() > Duration::from_secs(1) {
            if let Some(w) = writer.as_deref_mut() {
                let _ = w.flush(); // keeps the WAV header valid if we get killed
            }
            last_flush = Instant::now();
        }
    }
    // Stop, a failed capture or VAD: the phrase in progress still becomes a final.
    if silero.is_some() {
        segmenter.flush(&mut events);
        emit(speaker, shared, queue, epoch_ms, segmenter.position(), &mut events);
    }
    set_speaking(shared, speaker, false);
    vad_error.or_else(|| capture.error())
}

/// Sends the segmenter's events to the UI, the STT queue and auto-detect.
fn emit(speaker: Speaker, shared: &Shared, queue: &SttQueue, epoch_ms: u64, pos: u64, events: &mut Vec<VadEvent>) {
    // Utterance key shared by the vad, partial and final events: epoch ms of its start.
    let t_of = |start_sample: u64| epoch_ms + start_sample / 16;
    for ev in events.drain(..) {
        match ev {
            VadEvent::SpeechStart { start_sample } => {
                set_speaking(shared, speaker, true);
                let _ = shared.events.send(Event::Vad { speaker, active: true, t: t_of(start_sample) });
            }
            VadEvent::Resume { .. } => {
                if speaker == Speaker::Them
                    && let Some(a) = shared.try_answerer()
                {
                    a.on_them_resumed();
                }
            }
            VadEvent::Discarded { start_sample } => {
                set_speaking(shared, speaker, false);
                let t = t_of(start_sample);
                let _ = shared.events.send(Event::Vad { speaker, active: false, t });
                // The UI shows a row from speech start on; an empty final removes it.
                let _ = shared.events.send(Event::Final { speaker, t, text: String::new(), question: false });
            }
            VadEvent::SpeechEnd(_) | VadEvent::Pause(_) => {
                let (utt, speculative) = match ev {
                    VadEvent::SpeechEnd(u) => {
                        // A forced split (max utterance length) happens mid-speech.
                        set_speaking(shared, speaker, u.forced);
                        let _ = shared.events.send(Event::Vad { speaker, active: false, t: t_of(u.start_sample) });
                        (u, false)
                    }
                    VadEvent::Pause(u) => (u, true),
                    _ => unreachable!(),
                };
                let behind_ms = (pos.saturating_sub(utt.speech_end_sample)) / 16;
                let now = Instant::now();
                queue.push(Job {
                    speaker,
                    t_ms: t_of(utt.start_sample),
                    speech_end: now.checked_sub(Duration::from_millis(behind_ms)).unwrap_or(now),
                    queued: now,
                    utt,
                    speculative,
                    partial: false,
                });
            }
        }
    }
}

fn set_speaking(shared: &Shared, speaker: Speaker, active: bool) {
    if speaker == Speaker::Them {
        shared.them_speaking.store(active, Ordering::Relaxed);
    }
}

fn sleep_unless_stopped(d: Duration, stop: &AtomicBool) {
    let until = Instant::now() + d;
    while Instant::now() < until && !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn timestamp() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    format!("{secs}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utt(start_sample: u64, forced: bool) -> Utterance {
        Utterance { start_sample, samples: vec![0.0; 16], speech_end_sample: start_sample + 16, forced }
    }

    #[test]
    fn vad_events_become_ui_events_and_stt_jobs() {
        let (shared, mut rx) = Shared::for_test();
        let queue = SttQueue::default();
        let epoch = 1_000_000;
        let mut events = vec![
            VadEvent::SpeechStart { start_sample: 1600 },
            VadEvent::Pause(utt(1600, false)),
            VadEvent::SpeechEnd(utt(1600, true)),
            VadEvent::Discarded { start_sample: 32_000 },
        ];
        emit(Speaker::Them, &shared, &queue, epoch, 48_000, &mut events);
        assert!(events.is_empty());

        let mut ui = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            ui.push(serde_json::to_string(&ev).unwrap());
        }
        // Keys are epoch ms of the start: 1600 samples at 16 kHz = 100 ms.
        assert_eq!(ui.len(), 4, "{ui:?}");
        assert!(ui[0].contains(r#""ev":"vad""#) && ui[0].contains(r#""active":true"#) && ui[0].contains(&format!("{}", epoch + 100)));
        assert!(ui[1].contains(r#""active":false"#), "a speech end turns the dot off");
        assert!(
            ui[3].contains(r#""ev":"final""#) && ui[3].contains(r#""text":"""#) && ui[3].contains(&format!("{}", epoch + 2000)),
            "a discarded one removes its row"
        );
        // The forced split keeps "them" speaking until the discarded end.
        assert!(!shared.them_speaking.load(Ordering::Relaxed));

        queue.close();
        let jobs: Vec<Job> = std::iter::from_fn(|| queue.pop()).collect();
        // The final supersedes the speculative decode still waiting in the queue.
        assert_eq!(jobs.iter().map(|j| (j.t_ms, j.speculative)).collect::<Vec<_>>(), [(epoch + 100, false)]);
    }

    #[test]
    fn a_forced_split_keeps_them_speaking_and_me_never_touches_the_flag() {
        let (shared, _rx) = Shared::for_test();
        let queue = SttQueue::default();
        emit(Speaker::Them, &shared, &queue, 0, 0, &mut vec![VadEvent::SpeechStart { start_sample: 0 }, VadEvent::SpeechEnd(utt(0, true))]);
        assert!(shared.them_speaking.load(Ordering::Relaxed));
        emit(Speaker::Me, &shared, &queue, 0, 0, &mut vec![VadEvent::Discarded { start_sample: 0 }]);
        assert!(shared.them_speaking.load(Ordering::Relaxed));
    }
}
