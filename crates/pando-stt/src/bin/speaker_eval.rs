//! `speaker-eval`: same/different-speaker scores of a speaker model, to pick a threshold.
//!
//! The list has one clip per line, `speaker<TAB>path.wav` (16 kHz). No audio is committed.
//! For each speaker it averages `--enrol` clips (like a client's enrolment) and scores the rest
//! of that speaker's clips and everybody else's; it repeats this with several enrolment sets.
//!
//! usage: speaker-eval --list clips.tsv --model campplus.onnx [--seconds 3] [--enrol 6]

use std::path::{Path, PathBuf};
use std::time::Instant;

use pando_stt::{OnnxSpeaker, SpeakerEmbedder};

struct Args {
    list: PathBuf,
    model: PathBuf,
    seconds: f32,
    enrol: usize,
}

fn args() -> Result<Args, String> {
    let mut a = Args {
        list: PathBuf::new(),
        model: PathBuf::new(),
        seconds: 3.0,
        enrol: 6,
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let v = it.next().ok_or(format!("{k} needs a value"))?;
        match k.as_str() {
            "--list" => a.list = v.into(),
            "--model" => a.model = v.into(),
            "--seconds" => a.seconds = v.parse().map_err(|e| format!("{e}"))?,
            "--enrol" => a.enrol = v.parse().map_err(|e| format!("{e}"))?,
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if a.enrol == 0 {
        return Err("--enrol must be at least 1".into());
    }
    Ok(a)
}

fn read_wav(path: &Path) -> Result<Vec<f32>, String> {
    let err = |e: hound::Error| format!("{}: {e}", path.display());
    let mut r = hound::WavReader::open(path).map_err(err)?;
    let spec = r.spec();
    if spec.sample_rate != voice_proto::STT_SAMPLE_RATE {
        return Err(format!("{}: not 16 kHz", path.display()));
    }
    let step = usize::from(spec.channels);
    match spec.sample_format {
        hound::SampleFormat::Float => r.samples::<f32>().step_by(step).collect::<Result<_, _>>(),
        hound::SampleFormat::Int => {
            let scale = (1u64 << (spec.bits_per_sample - 1)) as f32;
            r.samples::<i32>()
                .step_by(step)
                .map(|s| s.map(|s| s as f32 / scale))
                .collect()
        }
    }
    .map_err(err)
}

/// The analysed part of a clip: `seconds` long, after the first second when there is room.
fn crop(pcm: &[f32], seconds: f32) -> &[f32] {
    let n = ((seconds * voice_proto::STT_SAMPLE_RATE as f32) as usize).min(pcm.len());
    let start = (voice_proto::STT_SAMPLE_RATE as usize).min(pcm.len() - n);
    &pcm[start..start + n]
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

fn mean_unit(vs: &[&[f32]]) -> Vec<f32> {
    let mut m: Vec<f32> = vec![0.0; vs.first().map_or(0, |v| v.len())];
    for v in vs {
        for (a, b) in m.iter_mut().zip(*v) {
            *a += b;
        }
    }
    let norm = dot(&m, &m).sqrt().max(f32::EPSILON);
    m.iter().map(|x| x / norm).collect()
}

/// Share of `same` below and of `other` at or above the threshold.
fn rates(same: &[f32], other: &[f32], t: f32) -> (f32, f32) {
    let share = |n: usize, of: usize| n as f32 / of.max(1) as f32;
    (
        share(same.iter().filter(|s| **s < t).count(), same.len()),
        share(other.iter().filter(|s| **s >= t).count(), other.len()),
    )
}

/// Equal error rate and its threshold, searched in steps of 0.005.
fn eer(same: &[f32], other: &[f32]) -> (f32, f32) {
    let mut best = (f32::MAX, 0.0, 0.0);
    for i in 0..=200 {
        let t = i as f32 * 0.005;
        let (fr, fa) = rates(same, other, t);
        if (fr - fa).abs() < best.0 {
            best = ((fr - fa).abs(), (fr + fa) / 2.0, t);
        }
    }
    (best.1, best.2)
}

fn run() -> Result<(), String> {
    let a = args()?;
    let t = Instant::now();
    let mut model = OnnxSpeaker::load_file(&a.model).map_err(|e| e.to_string())?;
    println!("load {:.0} ms", t.elapsed().as_secs_f32() * 1e3);
    let list = std::fs::read_to_string(&a.list).map_err(|e| e.to_string())?;
    let mut clips: Vec<(String, Vec<f32>)> = Vec::new();
    let mut ms = Vec::new();
    for line in list.lines().filter(|l| !l.trim().is_empty()) {
        let (speaker, path) = line
            .split_once('\t')
            .ok_or("list lines are speaker<TAB>path")?;
        let pcm = read_wav(Path::new(path))?;
        let t = Instant::now();
        let v = model
            .embed(crop(&pcm, a.seconds))
            .map_err(|e| format!("{path}: {e}"))?;
        ms.push(t.elapsed().as_secs_f32() * 1e3);
        clips.push((speaker.to_owned(), v));
    }
    ms.sort_by(f32::total_cmp);
    let mut speakers: Vec<&str> = clips.iter().map(|c| c.0.as_str()).collect();
    speakers.sort_unstable();
    speakers.dedup();
    let (mut same, mut other) = (Vec::new(), Vec::new());
    for s in &speakers {
        let own: Vec<&[f32]> = clips
            .iter()
            .filter(|c| c.0 == *s)
            .map(|c| c.1.as_slice())
            .collect();
        if own.len() <= a.enrol {
            continue;
        }
        for shift in 0..own.len() {
            let mut order = own.clone();
            order.rotate_left(shift);
            let reference = mean_unit(&order[..a.enrol]);
            same.extend(order[a.enrol..].iter().map(|v| dot(v, &reference)));
            other.extend(
                clips
                    .iter()
                    .filter(|c| c.0 != *s)
                    .map(|c| dot(&c.1, &reference)),
            );
        }
    }
    if same.is_empty() || other.is_empty() {
        return Err("needs two speakers, one of them with more clips than --enrol".into());
    }
    println!(
        "{} clips, {} speakers, {} s, {} enrolment clips; embed median {:.0} ms, max {:.0} ms",
        clips.len(),
        speakers.len(),
        a.seconds,
        a.enrol,
        ms[ms.len() / 2],
        ms[ms.len() - 1]
    );
    let (rate, at) = eer(&same, &other);
    println!("EER {:.1} % at {at:.2}", rate * 100.0);
    println!("threshold  user rejected %  other accepted %");
    for i in 0..=8 {
        let t = 0.30 + i as f32 * 0.05;
        let (fr, fa) = rates(&same, &other, t);
        println!(
            "{t:.2}       {:>6.1}           {:>6.1}",
            fr * 100.0,
            fa * 100.0
        );
    }
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("speaker-eval: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separable_scores_have_no_error() {
        let (same, other) = ([0.7, 0.8, 0.9], [0.1, 0.2, 0.3]);
        assert_eq!(eer(&same, &other).0, 0.0);
        assert_eq!(rates(&same, &other, 0.5), (0.0, 0.0));
        assert_eq!(rates(&same, &other, 0.75), (1.0 / 3.0, 0.0));
        assert_eq!(rates(&same, &other, 0.0), (0.0, 1.0));
    }

    #[test]
    fn crops_skip_the_first_second_only_when_there_is_room() {
        let clip = |secs: usize| vec![0.0; 16_000 * secs];
        assert_eq!(crop(&clip(5), 3.0).len(), 48_000);
        assert_eq!(crop(&clip(2), 3.0).len(), 32_000);
        assert_eq!(crop(&[], 3.0).len(), 0);
    }
}
