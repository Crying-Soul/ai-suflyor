//! End-of-turn detection (smart-turn v3.2 from pipecat-ai, BSD-2): ONNX classifier over
//! whisper-style log-mel features of the utterance in progress. `mel.rs` is the feature
//! pipeline, this module the ORT session and `prob`.

pub mod mel;

use anyhow::Context;
use ort::session::Session;
use ort::value::Value;

/// End-of-turn probability for `audio` (16 kHz mono f32): log-mel features, then ONNX.
pub struct Eot {
    session: Session, // holds the ONNX environment
}

impl Eot {
    pub fn load(model_path: &std::path::Path) -> anyhow::Result<Eot> {
        let env = ort::init().build().context("init ONNX environment")?;
        let session = Session::builder(&env)?.commit_from_file(model_path)?;
        Ok(Eot { session })
    }

    /// Probability in [0, 1] that the turn is complete. ~60 ms on one CPU thread.
    pub fn prob(&mut self, audio: &[f32]) -> anyhow::Result<f32> {
        let input = Value::from_array(([1, mel::N_MELS, mel::N_FRAMES], mel::features(audio)))?;
        let out = self.session.run(ort::inputs!["input_features" => input])?;
        let view = out[0].try_extract_array::<f32>()?;
        view.iter().next().copied().ok_or_else(|| anyhow::anyhow!("eot model returned empty output"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The full pipeline (features + model) on the golden sample, against the python prob.
    #[test]
    fn prob_matches_python_reference() {
        let raw = include_bytes!("../testdata/sample.wav");
        let data = &raw[44..];
        let audio: Vec<f32> = data.as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes(*c) as f32 / 32768.0).collect();
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../eot/smart-turn-v3.2-cpu.onnx");
        if !model.exists() {
            eprintln!("skipping: {} is not checked out", model.display());
            return;
        }
        let mut eot = Eot::load(&model).unwrap();
        let p = eot.prob(&audio).unwrap();
        let want: f32 = std::fs::read_to_string("testdata/prob.txt").unwrap().trim().parse().unwrap();
        // Wide on purpose: the golden sample is near the decision boundary, and another CPU's MLAS
        // path (AVX-512 on the CI runners ~1.6e-2, Apple Silicon NEON ~3.0e-2) moves the model
        // output vs the python run. Feature drift is guarded by the mel tests; this only checks
        // the pipeline wiring.
        assert!((p - want).abs() < 4e-2, "prob {p} vs python {want}");
    }
}
