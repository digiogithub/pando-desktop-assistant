#![allow(clippy::expect_used)]
//! Needs the speaker model; run with `cargo test -p pando-stt --test speaker_live -- --ignored`.
//! Model path: `$PANDO_SPEAKER_MODEL` (manifest id `campplus-sv-zh-en`).

use pando_stt::{OnnxSpeaker, SpeakerEmbedder};

#[test]
#[ignore = "needs the CAM++ speaker model"]
fn the_same_voice_scores_higher_than_noise() {
    let model = std::env::var_os("PANDO_SPEAKER_MODEL").expect("PANDO_SPEAKER_MODEL");
    let mut s = OnnxSpeaker::load_file(model.as_ref()).expect("load");
    assert_eq!(s.dim(), 192);
    let wav =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/oye_pando_es.wav");
    let voice: Vec<f32> = hound::WavReader::open(wav)
        .expect("fixture")
        .samples::<i16>()
        .map(|v| f32::from(v.expect("sample")) / 32_768.0)
        .collect();
    let mut seed = 7u32;
    let noise: Vec<f32> = (0..32_000)
        .map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 24) as f32 * 0.2 - 0.1
        })
        .collect();
    let half = voice.len() / 2;
    let a = s.embed(&voice[..half]).expect("first half");
    let b = s.embed(&voice[half..]).expect("second half");
    let n = s.embed(&noise).expect("noise");
    let dot = |x: &[f32], y: &[f32]| x.iter().zip(y).map(|(x, y)| x * y).sum::<f32>();
    assert!((dot(&a, &a) - 1.0).abs() < 1e-3, "unit length");
    println!("voice {} noise {}", dot(&a, &b), dot(&a, &n));
    assert!(dot(&a, &b) > dot(&a, &n) + 0.2);
}
