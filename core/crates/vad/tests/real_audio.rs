//! Silero + the segmenter on the recorded questions in `core/testdata`: the model the app ships and
//! real speech, so an `ort` or model bump that breaks detection fails here, not in a call.

use std::path::{Path, PathBuf};

use vad::{Segmenter, SegmenterConfig, Silero, VadEvent};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// (start s, end s) of each kept utterance, and how many Pause snapshots came.
fn utterances(samples: &[f32]) -> (Vec<(f32, f32)>, usize) {
    let mut silero = Silero::new(&root().join("../models/silero_vad.onnx")).unwrap();
    let cfg = SegmenterConfig { min_silence_ms: 500, early_silence_ms: 250, ..Default::default() };
    let mut seg = Segmenter::new(cfg);
    let mut events = Vec::new();
    // Chunks the size a capture callback hands over (10 ms).
    for chunk in samples.chunks(160) {
        seg.push(chunk, &mut |w| silero.prob(w), &mut events).unwrap();
    }
    seg.flush(&mut events);
    let pauses = events.iter().filter(|e| matches!(e, VadEvent::Pause(_))).count();
    let spans = events
        .iter()
        .filter_map(|e| match e {
            VadEvent::SpeechEnd(u) => Some((u.start_sample as f32 / 16_000.0, u.speech_end_sample as f32 / 16_000.0)),
            _ => None,
        })
        .collect();
    (spans, pauses)
}

fn wav(name: &str) -> Vec<f32> {
    let mut r = hound::WavReader::open(root().join("testdata").join(name)).unwrap();
    r.samples::<i16>().map(|s| s.unwrap() as f32 / 32768.0).collect()
}

#[test]
fn recorded_questions_are_found() {
    // Speech ends as measured with silero_vad.onnx in models/ (2026-12-01), ±0.25 s.
    let expected: [(&str, &[f32]); 4] =
        [("short_why.wav", &[2.59]), ("mid_k8s.wav", &[4.8]), ("ru_question.wav", &[7.26]), ("long_design.wav", &[6.59, 15.33])];
    for (name, ends) in expected {
        let (spans, pauses) = utterances(&wav(name));
        assert_eq!(spans.len(), ends.len(), "{name}: {spans:?}");
        for ((start, end), want) in spans.iter().zip(ends) {
            assert!((end - want).abs() <= 0.25 && end - start > 1.0, "{name}: {spans:?}");
        }
        assert!(pauses >= spans.len(), "{name}: every end is announced by a Pause (speculative mode), got {pauses}");
    }
}

#[test]
fn silence_and_faint_noise_are_not_speech() {
    assert_eq!(utterances(&vec![0.0; 48_000]).0, [] as [(f32, f32); 0]);
    let mut x = 1u32;
    let noise: Vec<f32> = (0..48_000)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x as f32 / u32::MAX as f32 - 0.5) * 0.002
        })
        .collect();
    assert_eq!(utterances(&noise).0, [] as [(f32, f32); 0]);
}
