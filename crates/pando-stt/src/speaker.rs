//! Speaker embeddings (ADR 0010): audio in, unit vector out.
//!
//! The worker never stores or compares voices: the client keeps the enrolment and decides with
//! the dot product of two vectors. This is a filter, not authentication (a recording passes).
//!
//! Inference is pure Rust (`tract-onnx`), so it needs neither ONNX Runtime nor sherpa-onnx.

use std::f32::consts::PI;
use std::fmt;
use std::path::Path;
use std::sync::Arc;

use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};
use tract_onnx::prelude::*;

use crate::stt::SttError;

const SAMPLE_RATE: usize = voice_proto::STT_SAMPLE_RATE as usize;
/// Shortest clip accepted: below this the vector says little about the speaker.
pub const MIN_SAMPLES: usize = SAMPLE_RATE / 2;
/// Audio past this point is ignored, which bounds the latency of one request.
pub const MAX_SAMPLES: usize = SAMPLE_RATE * 10;
/// Clips quieter than this (RMS) are digital silence.
const MIN_RMS: f32 = 1e-5;

/// Turns audio into a speaker vector.
pub trait SpeakerEmbedder {
    /// Length of the vectors.
    fn dim(&self) -> usize;

    /// L2-normalised embedding of 16 kHz mono f32 PCM.
    fn embed(&mut self, pcm: &[f32]) -> Result<Vec<f32>, SttError>;
}

const FRAME: usize = 400;
const HOP: usize = 160;
const FFT_SIZE: usize = 512;
/// Mel bins per frame.
pub const MEL_BINS: usize = 80;

/// Kaldi-compatible log-mel filterbank with per-utterance mean normalisation: 25 ms Povey window,
/// 10 ms hop, 0.97 pre-emphasis, 20 Hz to Nyquist, no dither. These are the features 3D-Speaker
/// models are trained with; other settings (sherpa-onnx's included) give different vectors.
pub struct Fbank {
    window: Vec<f32>,
    /// First FFT bin and weights of each triangular filter.
    filters: Vec<(usize, Vec<f32>)>,
    fft: Arc<dyn Fft<f32>>,
}

impl fmt::Debug for Fbank {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Fbank").finish_non_exhaustive()
    }
}

impl Default for Fbank {
    fn default() -> Self {
        let mel = |hz: f32| 1127.0 * (1.0 + hz / 700.0).ln();
        let low = mel(20.0);
        let step = (mel(SAMPLE_RATE as f32 / 2.0) - low) / (MEL_BINS + 1) as f32;
        let filters = (0..MEL_BINS)
            .map(|b| {
                let left = low + b as f32 * step;
                let (center, right) = (left + step, left + 2.0 * step);
                let mut first = 0;
                let mut weights = Vec::new();
                for k in 0..FFT_SIZE / 2 {
                    let m = mel(k as f32 * SAMPLE_RATE as f32 / FFT_SIZE as f32);
                    if m > left && m < right {
                        if weights.is_empty() {
                            first = k;
                        }
                        weights.push(if m <= center {
                            (m - left) / step
                        } else {
                            (right - m) / step
                        });
                    }
                }
                (first, weights)
            })
            .collect();
        Self {
            window: (0..FRAME)
                .map(|i| {
                    let hann = 0.5 - 0.5 * (2.0 * PI * i as f32 / (FRAME - 1) as f32).cos();
                    hann.powf(0.85)
                })
                .collect(),
            filters,
            fft: FftPlanner::new().plan_fft_forward(FFT_SIZE),
        }
    }
}

impl Fbank {
    /// Frame count and row-major `frames x MEL_BINS` features.
    pub fn compute(&self, pcm: &[f32]) -> (usize, Vec<f32>) {
        if pcm.len() < FRAME {
            return (0, Vec::new());
        }
        let frames = 1 + (pcm.len() - FRAME) / HOP;
        let mut out = Vec::with_capacity(frames * MEL_BINS);
        let mut spectrum = vec![Complex::new(0.0f32, 0.0); FFT_SIZE];
        for frame in pcm.windows(FRAME).step_by(HOP) {
            let mean = frame.iter().sum::<f32>() / FRAME as f32;
            // Kaldi works on 16-bit sample values.
            let sample = |i: usize| (frame[i] - mean) * 32_768.0;
            spectrum.fill(Complex::new(0.0, 0.0));
            for (i, (c, w)) in spectrum.iter_mut().zip(&self.window).enumerate() {
                c.re = (sample(i) - 0.97 * sample(i.saturating_sub(1))) * w;
            }
            self.fft.process(&mut spectrum);
            for (first, weights) in &self.filters {
                let energy: f32 = weights
                    .iter()
                    .zip(&spectrum[*first..])
                    .map(|(w, c)| w * c.norm_sqr())
                    .sum();
                out.push(energy.max(f32::EPSILON).ln());
            }
        }
        for bin in 0..MEL_BINS {
            let mean = out.iter().skip(bin).step_by(MEL_BINS).sum::<f32>() / frames as f32;
            for v in out.iter_mut().skip(bin).step_by(MEL_BINS) {
                *v -= mean;
            }
        }
        (frames, out)
    }
}

/// A 3D-Speaker style ONNX model: input `[1, frames, 80]`, output `[1, dim]`.
pub struct OnnxSpeaker {
    model: Arc<TypedRunnableModel>,
    fbank: Fbank,
    dim: usize,
}

impl fmt::Debug for OnnxSpeaker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OnnxSpeaker")
            .field("dim", &self.dim)
            .finish_non_exhaustive()
    }
}

impl OnnxSpeaker {
    /// Load and optimise the model, then run it once so that a wrong file fails here and not on
    /// the first request.
    pub fn load_file(path: &Path) -> Result<Self, SttError> {
        let model =
            load_model(path).map_err(|e| SttError::Load(format!("{}: {e:#}", path.display())))?;
        let mut speaker = Self {
            model,
            fbank: Fbank::default(),
            dim: 0,
        };
        let probe = vec![0.0; MIN_SAMPLES];
        let out = speaker
            .infer(&probe)
            .map_err(|e| SttError::Load(format!("{}: {e:#}", path.display())))?;
        if out.is_empty() {
            return Err(SttError::Load("the model returned an empty vector".into()));
        }
        speaker.dim = out.len();
        Ok(speaker)
    }

    fn infer(&self, pcm: &[f32]) -> TractResult<Vec<f32>> {
        let (frames, features) = self.fbank.compute(pcm);
        let input = tract_ndarray::Array3::from_shape_vec((1, frames, MEL_BINS), features)?;
        let out = self.model.run(tvec!(input.into_tensor().into()))?;
        Ok(out[0]
            .to_plain_array_view::<f32>()?
            .iter()
            .copied()
            .collect())
    }
}

fn load_model(path: &Path) -> TractResult<Arc<TypedRunnableModel>> {
    let mut model = tract_onnx::onnx().model_for_path(path)?;
    let frames = model.symbols.sym("T");
    model.set_input_fact(
        0,
        f32::fact([1.to_dim(), frames.into(), MEL_BINS.to_dim()]).into(),
    )?;
    model.into_optimized()?.into_runnable()
}

impl SpeakerEmbedder for OnnxSpeaker {
    fn dim(&self) -> usize {
        self.dim
    }

    fn embed(&mut self, pcm: &[f32]) -> Result<Vec<f32>, SttError> {
        let pcm = usable(pcm)?;
        let v = self
            .infer(pcm)
            .map_err(|e| SttError::Engine(format!("{e:#}")))?;
        normalise(v)
    }
}

/// Reject audio that cannot identify anyone and cap its length.
fn usable(pcm: &[f32]) -> Result<&[f32], SttError> {
    if pcm.len() < MIN_SAMPLES {
        return Err(SttError::Invalid(format!(
            "{} samples, a speaker embedding needs at least {MIN_SAMPLES}",
            pcm.len()
        )));
    }
    let pcm = &pcm[..pcm.len().min(MAX_SAMPLES)];
    if pcm.iter().any(|s| !s.is_finite()) {
        return Err(SttError::Invalid("the audio has non-finite samples".into()));
    }
    let rms = (pcm.iter().map(|s| s * s).sum::<f32>() / pcm.len() as f32).sqrt();
    if rms < MIN_RMS {
        return Err(SttError::Invalid("the audio is silent".into()));
    }
    Ok(pcm)
}

/// Scale to unit length. A zero or non-finite vector is an error: a client comparing it would
/// get a meaningless score.
fn normalise(mut v: Vec<f32>) -> Result<Vec<f32>, SttError> {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if !norm.is_finite() || norm <= f32::EPSILON {
        return Err(SttError::Engine("degenerate speaker embedding".into()));
    }
    for x in &mut v {
        *x /= norm;
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Same formula as the fixture: a 200 Hz to 6 kHz chirp, a 440 Hz tone and faint noise (so
    /// that no band holds only rounding error), 0.2 s.
    fn chirp() -> Vec<f32> {
        use std::f64::consts::TAU;
        let mut seed = 1u32;
        (0..3200)
            .map(|i| {
                let t = f64::from(i) / 16_000.0;
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = f64::from(seed >> 8) / f64::from(1u32 << 24) - 0.5;
                (0.3 * (TAU * (200.0 * t + 0.5 * 29_000.0 * t * t)).sin()
                    + 0.1 * (TAU * 440.0 * t).sin()
                    + 0.02 * noise) as f32
            })
            .collect()
    }

    /// Reference produced with kaldi-native-fbank (Kaldi defaults, 80 bins, no dither).
    #[test]
    fn features_match_kaldi() {
        let want: Vec<Vec<f32>> =
            serde_json::from_str(include_str!("../tests/fixtures/fbank_chirp.json"))
                .expect("fixture");
        let (frames, got) = Fbank::default().compute(&chirp());
        assert_eq!(frames, want.len());
        for (i, (g, w)) in got.iter().zip(want.iter().flatten()).enumerate() {
            assert!((g - w).abs() < 0.005, "value {i}: {g} vs {w}");
        }
    }

    #[test]
    fn features_ignore_the_volume() {
        let loud = chirp();
        let quiet: Vec<f32> = loud.iter().map(|s| s * 0.25).collect();
        let f = Fbank::default();
        for (a, b) in f.compute(&loud).1.iter().zip(f.compute(&quiet).1) {
            assert!((a - b).abs() < 0.02, "{a} vs {b}");
        }
    }

    #[test]
    fn too_little_audio_has_no_frames() {
        assert_eq!(Fbank::default().compute(&[0.1; FRAME - 1]).0, 0);
        assert_eq!(Fbank::default().compute(&[0.1; FRAME]).0, 1);
    }

    #[test]
    fn unusable_audio_is_refused() {
        let bad = |pcm: &[f32]| matches!(usable(pcm), Err(SttError::Invalid(_)));
        assert!(bad(&[0.1; MIN_SAMPLES - 1]));
        assert!(bad(&[0.0; MIN_SAMPLES]));
        let mut nan = vec![0.1; MIN_SAMPLES];
        nan[7] = f32::NAN;
        assert!(bad(&nan));
        let long = vec![0.1; MAX_SAMPLES + 5];
        assert_eq!(usable(&long).expect("capped").len(), MAX_SAMPLES);
    }

    #[test]
    fn vectors_are_unit_length_or_an_error() {
        assert_eq!(normalise(vec![3.0, 4.0]).expect("unit"), [0.6, 0.8]);
        assert!(normalise(vec![0.0; 4]).is_err());
        assert!(normalise(vec![f32::NAN, 1.0]).is_err());
    }

    #[test]
    fn a_missing_or_broken_model_is_a_load_error() {
        let missing = OnnxSpeaker::load_file(Path::new("/nonexistent/model.onnx"));
        assert!(matches!(missing, Err(SttError::Load(_))));
        let not_onnx = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        assert!(matches!(
            OnnxSpeaker::load_file(&not_onnx),
            Err(SttError::Load(_))
        ));
    }
}
