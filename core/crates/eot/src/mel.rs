//! Log-mel features matching `transformers.WhisperFeatureExtractor(chunk_length=8)`:
//! zero-mean/unit-var normalization of the window, reflect-pad 200, 800 Hann frames
//! (n_fft 400, hop 160), power spectrum, the whisper mel filter bank (Slaney scale,
//! Slaney norm), log10, clamp to max-8, scale to [0, 2].

use rustfft::{Fft, FftPlanner};

pub const SAMPLE_RATE: usize = 16_000;
pub const N_FFT: usize = 400;
pub const HOP: usize = 160;
pub const N_MELS: usize = 80;
pub const N_FRAMES: usize = 800;
/// Full model input: 8 s, zero-padded at the start.
pub const WINDOW: usize = 8 * SAMPLE_RATE;
const N_BINS: usize = N_FFT / 2 + 1;

/// Zero-mean unit-variance over the whole window (what `fe` does with `do_normalize`).
fn normalize(x: &mut [f64]) {
    let n = x.len() as f64;
    let mean = x.iter().sum::<f64>() / n;
    let var = x.iter().map(|s| (s - mean) * (s - mean)).sum::<f64>() / n;
    let scale = (var + 1e-7).sqrt();
    for s in x.iter_mut() {
        *s = (*s - mean) / scale;
    }
}

/// The whisper mel filter bank as (N_BINS, N_MELS): Slaney mel scale, Slaney norm.
fn mel_filterbank() -> Vec<f64> {
    // Slaney mel: linear below 1 kHz, log above; step = 200/3, logstep = ln(6.4)/27.
    let (f_sp, min_log_hz, logstep) = (200.0 / 3.0, 1000.0, (6.4f64).ln() / 27.0);
    let min_log_mel = min_log_hz / f_sp;
    let hz_to_mel = |f: f64| if f < min_log_hz { f / f_sp } else { min_log_mel + (f / min_log_hz).ln() / logstep };
    let mel_to_hz = |m: f64| if m < min_log_mel { m * f_sp } else { min_log_hz * ((m - min_log_mel) * logstep).exp() };
    let mel_max = hz_to_mel(8000.0);
    let filter_freqs: Vec<f64> = (0..N_MELS + 2).map(|i| mel_to_hz(mel_max * i as f64 / (N_MELS + 1) as f64)).collect();
    let fft_freqs: Vec<f64> = (0..N_BINS).map(|i| 8000.0 * i as f64 / (N_BINS - 1) as f64).collect();
    let mut fb = vec![0.0_f64; N_BINS * N_MELS];
    for (j, f) in fft_freqs.iter().enumerate() {
        for (m, band) in filter_freqs.windows(3).enumerate() {
            let up = (band[2] - f) / (band[2] - band[1]);
            let down = (band[0] - f) / (band[0] - band[1]);
            fb[j * N_MELS + m] = down.min(up).max(0.0);
        }
    }
    for (m, band) in filter_freqs.windows(3).enumerate() {
        let enorm = 2.0 / (band[2] - band[0]);
        for j in 0..N_BINS {
            fb[j * N_MELS + m] *= enorm;
        }
    }
    fb
}

fn filterbank_lazy() -> &'static Vec<f64> {
    use std::sync::OnceLock;
    static FB: OnceLock<Vec<f64>> = OnceLock::new();
    FB.get_or_init(mel_filterbank)
}

/// The 400-point forward plan, built once (rustfft planning is the slow part).
fn fft_lazy() -> std::sync::Arc<dyn Fft<f64>> {
    use std::sync::OnceLock;
    static FFT: OnceLock<std::sync::Arc<dyn Fft<f64>>> = OnceLock::new();
    FFT.get_or_init(|| FftPlanner::<f64>::new().plan_fft_forward(N_FFT)).clone()
}

/// Pads/truncates to the last 8 s (smart-turn: `truncate_audio_to_last_n_seconds`).
fn window(samples: &[f32]) -> Vec<f32> {
    if samples.len() > WINDOW {
        return samples[samples.len() - WINDOW..].to_vec();
    }
    let mut out = vec![0.0_f32; WINDOW - samples.len()];
    out.extend_from_slice(samples);
    out
}

/// (N_MELS, N_FRAMES) input features for the ONNX model, row-major.
pub fn features(audio: &[f32]) -> Vec<f32> {
    let audio = window(audio);
    let mut norm = vec![0.0_f64; WINDOW];
    for (s, a) in norm.iter_mut().zip(&audio) {
        *s = *a as f64;
    }
    normalize(&mut norm);
    let mut x = vec![0.0_f64; WINDOW + N_FFT];
    for (i, s) in x.iter_mut().enumerate() {
        let src = if i < N_FFT / 2 {
            N_FFT / 2 - i
        } else if i >= N_FFT / 2 + WINDOW {
            2 * WINDOW + N_FFT / 2 - i - 2
        } else {
            i - N_FFT / 2
        };
        *s = norm[src];
    }
    let fft = fft_lazy();
    let mut frame = vec![rustfft::num_complex::Complex::new(0.0, 0.0); N_FFT];
    let hann: Vec<f64> = (0..N_FFT).map(|i| 0.5 * (1.0 - (std::f64::consts::TAU * i as f64 / N_FFT as f64).cos())).collect();
    let fb = filterbank_lazy();
    let mut power = vec![0.0_f64; N_BINS * N_FRAMES];
    for t in 0..N_FRAMES {
        let off = t * HOP;
        for (i, c) in frame.iter_mut().enumerate() {
            c.re = x[off + i] * hann[i];
            c.im = 0.0;
        }
        fft.process(&mut frame);
        for (j, c) in frame.iter().take(N_BINS).enumerate() {
            power[t * N_BINS + j] = c.re * c.re + c.im * c.im;
        }
    }
    let mut log_spec = vec![0.0_f64; N_MELS * N_FRAMES];
    for t in 0..N_FRAMES {
        let p = &power[t * N_BINS..(t + 1) * N_BINS];
        for (j, pj) in p.iter().enumerate() {
            if *pj < 1e-10 {
                continue;
            }
            let row = &fb[j * N_MELS..(j + 1) * N_MELS];
            for (m, w) in row.iter().enumerate() {
                log_spec[m * N_FRAMES + t] += w * pj;
            }
        }
    }
    for v in log_spec.iter_mut() {
        *v = v.max(1e-10).log10();
    }
    let max = log_spec.iter().cloned().fold(f64::MIN, f64::max);
    let floor = max - 8.0;
    log_spec.into_iter().map(|v| ((v.max(floor)) + 4.0) / 4.0).map(|v| v as f32).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Golden values from python (`make_ref.py`): the transformers feature extractor on
    /// `testdata/sample.wav` (features) and its mel filter bank, plus the model prob (`lib.rs`).
    #[test]
    fn filterbank_matches_transformers() {
        let fb = mel_filterbank();
        let bytes = include_bytes!("../testdata/mel.bin"); // (N_BINS, N_MELS) f32
        let mut worst = (0.0_f64, 0);
        for (i, b) in bytes.as_chunks::<4>().0.iter().enumerate() {
            let d = (fb[i] - f32::from_le_bytes(*b) as f64).abs();
            if d > worst.0 {
                worst = (d, i);
            }
        }
        assert!(worst.0 < 1e-6, "filterbank diverges: {worst:?}");
    }

    #[test]
    fn features_match_transformers() {
        let raw = include_bytes!("../testdata/sample.wav");
        let data = &raw[44..]; // canonical 16-bit PCM mono 16k header
        let audio: Vec<f32> = data.as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes(*c) as f32 / 32768.0).collect();
        let mine = features(&audio);
        let want = include_bytes!("../testdata/features.bin");
        let mut worst = (0.0_f32, 0);
        for (i, b) in want.as_chunks::<4>().0.iter().enumerate() {
            let d = (mine[i] - f32::from_le_bytes(*b)).abs();
            if d > worst.0 {
                worst = (d, i);
            }
        }
        assert!(worst.0 < 0.01, "features diverge: {worst:?}");
    }
}
