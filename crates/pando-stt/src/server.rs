//! The worker protocol loop: reads [`ToWorker`] frames, drives an [`Stt`] engine, writes
//! [`FromWorker`] frames. Single-threaded because the engines are not thread-safe.

use std::io::{Read, Write};
use std::path::Path;

use voice_proto::{
    ErrorCode, FromWorker, ProtoError, Role, ToWorker, negotiate, read_msg, write_msg,
};

use crate::handsfree::{HandsFree, HfEvent};
use crate::live::LiveStream;
use crate::speaker::SpeakerEmbedder;
use crate::stt::{Stt, SttError, SttOpts};
use crate::vad::{EnergySegmenter, SpeechSegmenter};
use crate::wake::{SttWakeVerifier, WakeConfig};

/// Builds an engine from a model path.
pub type Loader<'a> = dyn FnMut(&Path) -> Result<Box<dyn Stt>, SttError> + 'a;

/// Builds a speaker embedder from a model path.
pub type SpeakerLoader<'a> = dyn FnMut(&Path) -> Result<Box<dyn SpeakerEmbedder>, SttError> + 'a;

fn code_for(e: &SttError) -> ErrorCode {
    match e {
        SttError::Load(_) | SttError::AlreadyLoaded => ErrorCode::ModelLoad,
        SttError::Invalid(_) | SttError::Unsupported(_) => ErrorCode::BadRequest,
        SttError::Engine(_) | SttError::Json(_) => ErrorCode::Engine,
    }
}

fn err_msg(id: Option<u64>, e: &SttError) -> FromWorker {
    FromWorker::Error {
        id,
        code: code_for(e),
        message: e.to_string(),
    }
}

fn opts(lang: Option<String>, keywords: Vec<String>, word_ts: bool) -> SttOpts {
    SttOpts {
        lang,
        keywords,
        word_ts,
    }
}

/// Serve requests until `Shutdown`, end of input, or a fatal protocol error.
pub fn serve<R: Read, W: Write>(
    r: &mut R,
    w: &mut W,
    load: &mut Loader<'_>,
    load_speaker: &mut SpeakerLoader<'_>,
) -> Result<(), ProtoError> {
    let mut engine: Option<Box<dyn Stt>> = None;
    let mut speaker: Option<Box<dyn SpeakerEmbedder>> = None;
    let mut hands_free: Option<HandsFree> = None;
    // Push-to-talk audio is decoded phrase by phrase (see `live`).
    let mut live = LiveStream::default();
    while let Some(msg) = read_msg::<_, ToWorker>(r)? {
        // Hands-free control and audio can produce several replies per message.
        let msg = match msg {
            ToWorker::HandsFree {
                enabled,
                lang,
                keywords,
                sensitivity,
                vad_model,
            } => {
                hands_free = None;
                if enabled {
                    let wake = WakeConfig::from_sensitivity(sensitivity);
                    let segmenter = make_segmenter(vad_model.as_deref());
                    let mut opts = SttOpts {
                        lang: lang.clone(),
                        keywords: keywords.clone(),
                        word_ts: false,
                    };
                    opts.keywords
                        .extend(crate::wake::WAKE_BIAS.iter().map(|k| k.to_string()));
                    hands_free = Some(HandsFree::new(
                        segmenter,
                        Box::new(SttWakeVerifier::new(wake.clone(), lang, &keywords)),
                        wake,
                        opts,
                    ));
                }
                continue;
            }
            ToWorker::Audio { pcm } => {
                let (Some(hf), Some(stt)) = (hands_free.as_mut(), engine.as_mut()) else {
                    continue; // hands-free off or no model: drop the audio silently
                };
                match hf.push(&pcm, stt.as_mut()) {
                    Ok(events) => {
                        for e in events {
                            write_msg(w, &hf_message(e))?;
                        }
                    }
                    Err(e) => write_msg(w, &err_msg(None, &e))?,
                }
                continue;
            }
            other => other,
        };
        let reply = match msg {
            ToWorker::Hello { version } => match negotiate(version) {
                Ok(version) => Some(FromWorker::Hello {
                    version,
                    role: Role::Stt,
                }),
                Err((code, message)) => {
                    write_msg(
                        w,
                        &FromWorker::Error {
                            id: None,
                            code,
                            message,
                        },
                    )?;
                    return Ok(());
                }
            },
            ToWorker::LoadStt { model_path } => {
                engine = None; // release the process-global model first
                match load(Path::new(&model_path)) {
                    Ok(e) => {
                        engine = Some(e);
                        Some(FromWorker::Ready)
                    }
                    Err(e) => Some(err_msg(None, &e)),
                }
            }
            ToWorker::LoadSpeaker { model_path } => {
                speaker = None; // a failed load must not leave the previous model answering
                Some(match load_speaker(Path::new(&model_path)) {
                    Ok(s) => {
                        let dim = s.dim() as u32;
                        speaker = Some(s);
                        FromWorker::SpeakerReady { dim }
                    }
                    Err(e) => err_msg(None, &e),
                })
            }
            ToWorker::Embed { id, pcm } => Some(match speaker.as_mut() {
                None => FromWorker::Error {
                    id: Some(id),
                    code: ErrorCode::NotLoaded,
                    message: "no speaker model loaded".into(),
                },
                Some(s) => match s.embed(&pcm) {
                    Ok(vector) => FromWorker::Embedding { id, vector },
                    Err(e) => err_msg(Some(id), &e),
                },
            }),
            ToWorker::Transcribe {
                id,
                pcm,
                lang,
                keywords,
                word_ts,
            } => Some(match engine.as_mut() {
                None => not_loaded(Some(id)),
                Some(e) => match e.transcribe(&pcm, &opts(lang, keywords, word_ts)) {
                    Ok(t) => FromWorker::Transcript {
                        id,
                        text: t.text,
                        lang: t.lang,
                        words: t.words,
                        ttft_ms: t.ttft_ms,
                    },
                    Err(e) => err_msg(Some(id), &e),
                },
            }),
            ToWorker::StreamChunk {
                id,
                pcm,
                lang,
                keywords,
            } => Some(match engine.as_mut() {
                None => not_loaded(Some(id)),
                Some(e) => match live.chunk(id, &pcm, opts(lang, keywords, false), e.as_mut()) {
                    Ok(text) => FromWorker::Partial { id, text },
                    Err(e) => err_msg(Some(id), &e),
                },
            }),
            ToWorker::StreamStop { id } => Some(match engine.as_mut() {
                None => not_loaded(Some(id)),
                Some(e) => match live.stop(id, e.as_mut()) {
                    Ok(t) => FromWorker::Transcript {
                        id,
                        text: t.text,
                        lang: t.lang,
                        words: t.words,
                        ttft_ms: t.ttft_ms,
                    },
                    Err(e) => err_msg(Some(id), &e),
                },
            }),
            // Calls are synchronous: by the time a Cancel is read the work is already done.
            ToWorker::Cancel { .. } => None,
            ToWorker::Health => Some(FromWorker::Health {
                role: Role::Stt,
                loaded: engine.is_some(),
                rss_bytes: None,
            }),
            ToWorker::Shutdown => return Ok(()),
            ToWorker::HandsFree { .. } | ToWorker::Audio { .. } => None, // handled above
            ToWorker::LoadTts { .. } | ToWorker::Synth { .. } => Some(FromWorker::Error {
                id: None,
                code: ErrorCode::BadRequest,
                message: "this is the STT worker".into(),
            }),
        };
        if let Some(m) = reply {
            write_msg(w, &m)?;
        }
    }
    Ok(())
}

fn make_segmenter(vad_model: Option<&str>) -> Box<dyn SpeechSegmenter> {
    #[cfg(feature = "silero-vad")]
    if let Some(m) = vad_model {
        match crate::vad::SileroSegmenter::new(std::path::Path::new(m)) {
            Ok(s) => return Box::new(s),
            Err(e) => eprintln!("pando-stt: {e}; using the energy VAD"),
        }
    }
    #[cfg(not(feature = "silero-vad"))]
    if vad_model.is_some() {
        eprintln!("pando-stt: built without the silero-vad feature; using the energy VAD");
    }
    Box::new(EnergySegmenter::default())
}

fn hf_message(e: HfEvent) -> FromWorker {
    match e {
        HfEvent::SpeechStart => FromWorker::SpeechStart,
        HfEvent::SpeechEnd => FromWorker::SpeechEnd,
        HfEvent::Wake { score } => FromWorker::WakeWord { score },
        HfEvent::Utterance { text, lang } => FromWorker::Utterance { text, lang },
    }
}

fn not_loaded(id: Option<u64>) -> FromWorker {
    FromWorker::Error {
        id,
        code: ErrorCode::NotLoaded,
        message: "no speech model loaded".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stt::Transcript;
    use std::io::Cursor;
    use voice_proto::PROTOCOL_VERSION;

    #[derive(Debug)]
    struct Fake;
    impl Stt for Fake {
        fn name(&self) -> &'static str {
            "fake"
        }
        fn transcribe(&mut self, pcm: &[f32], o: &SttOpts) -> Result<Transcript, SttError> {
            Ok(Transcript {
                text: format!("{} samples, kw={}", pcm.len(), o.keywords.len()),
                lang: o.lang.clone().unwrap_or_default(),
                ..Default::default()
            })
        }
    }

    #[derive(Debug)]
    struct FakeSpeaker;
    impl SpeakerEmbedder for FakeSpeaker {
        fn dim(&self) -> usize {
            2
        }
        fn embed(&mut self, pcm: &[f32]) -> Result<Vec<f32>, SttError> {
            if pcm.is_empty() {
                return Err(SttError::Invalid("too short".into()));
            }
            Ok(vec![0.6, 0.8])
        }
    }

    #[test]
    fn speaker_embedding_works_without_a_speech_model() {
        let load = |p: &str| ToWorker::LoadSpeaker {
            model_path: p.into(),
        };
        let embed = |id, n| ToWorker::Embed {
            id,
            pcm: vec![0.1; n],
        };
        let code = |m: &FromWorker| match m {
            FromWorker::Error { id, code, .. } => Some((*id, *code)),
            _ => None,
        };
        let out = run(&[
            embed(1, 4),
            load("m"),
            embed(2, 4),
            embed(3, 0),
            load("bad"),
            embed(4, 4),
        ]);
        assert_eq!(out.len(), 6);
        assert_eq!(code(&out[0]), Some((Some(1), ErrorCode::NotLoaded)));
        assert_eq!(out[1], FromWorker::SpeakerReady { dim: 2 });
        assert_eq!(
            out[2],
            FromWorker::Embedding {
                id: 2,
                vector: vec![0.6, 0.8]
            }
        );
        assert_eq!(code(&out[3]), Some((Some(3), ErrorCode::BadRequest)));
        assert_eq!(code(&out[4]), Some((None, ErrorCode::ModelLoad)));
        // The previous model is gone after a failed load.
        assert_eq!(code(&out[5]), Some((Some(4), ErrorCode::NotLoaded)));
    }

    #[test]
    fn a_v2_client_is_answered_with_v2() {
        let out = run(&[ToWorker::Hello { version: 2 }]);
        assert_eq!(
            out,
            [FromWorker::Hello {
                version: 2,
                role: Role::Stt
            }]
        );
    }

    #[test]
    fn a_stream_is_captioned_per_chunk_and_the_stop_returns_the_whole_utterance() {
        let chunk = |id, secs: usize| ToWorker::StreamChunk {
            id,
            pcm: vec![0.3; 16_000 * secs],
            lang: Some("es".into()),
            keywords: Vec::new(),
        };
        let v = run(&[
            ToWorker::LoadStt {
                model_path: "x".into(),
            },
            chunk(1, 1),
            chunk(1, 1),
            ToWorker::StreamStop { id: 1 },
            ToWorker::StreamStop { id: 2 },
        ]);
        let partials: Vec<_> = v
            .iter()
            .filter_map(|m| match m {
                FromWorker::Partial { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        // No pause: the live phrase is re-decoded with all its audio each time.
        assert_eq!(partials, ["16000 samples, kw=0", "32000 samples, kw=0"]);
        let finals: Vec<_> = v
            .iter()
            .filter_map(|m| match m {
                FromWorker::Transcript { id, text, .. } => Some((*id, text.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(finals, [(1, "32000 samples, kw=0"), (2, "")]);
    }

    fn run(msgs: &[ToWorker]) -> Vec<FromWorker> {
        let mut input = Vec::new();
        for m in msgs {
            write_msg(&mut input, m).expect("write");
        }
        let mut out = Vec::new();
        let mut load = |_: &Path| -> Result<Box<dyn Stt>, SttError> { Ok(Box::new(Fake)) };
        let mut load_speaker = |p: &Path| -> Result<Box<dyn SpeakerEmbedder>, SttError> {
            if p == Path::new("bad") {
                return Err(SttError::Load("bad".into()));
            }
            Ok(Box::new(FakeSpeaker))
        };
        serve(
            &mut Cursor::new(input),
            &mut out,
            &mut load,
            &mut load_speaker,
        )
        .expect("serve");
        let mut cur = Cursor::new(out);
        let mut v = Vec::new();
        while let Some(m) = read_msg::<_, FromWorker>(&mut cur).expect("read") {
            v.push(m);
        }
        v
    }

    #[test]
    fn handshake_load_transcribe() {
        let out = run(&[
            ToWorker::Hello {
                version: PROTOCOL_VERSION,
            },
            ToWorker::LoadStt {
                model_path: "m".into(),
            },
            ToWorker::Transcribe {
                id: 1,
                pcm: vec![0.0; 10],
                lang: Some("es".into()),
                keywords: vec!["Pando".into()],
                word_ts: false,
            },
            ToWorker::Health,
            ToWorker::Shutdown,
        ]);
        assert!(matches!(
            out[0],
            FromWorker::Hello {
                role: Role::Stt,
                ..
            }
        ));
        assert_eq!(out[1], FromWorker::Ready);
        assert!(
            matches!(&out[2], FromWorker::Transcript { id: 1, text, lang, .. }
            if text == "10 samples, kw=1" && lang == "es")
        );
        assert!(matches!(out[3], FromWorker::Health { loaded: true, .. }));
    }

    #[test]
    fn hands_free_over_the_protocol() {
        let mut seed = 77u32;
        let mut noise = |n: usize, amp: f32| -> Vec<f32> {
            (0..n)
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    ((seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 2.0 * amp
                })
                .collect()
        };
        let mut msgs = vec![
            ToWorker::Hello {
                version: PROTOCOL_VERSION,
            },
            ToWorker::LoadStt {
                model_path: "m".into(),
            },
            ToWorker::HandsFree {
                enabled: true,
                lang: Some("es".into()),
                keywords: vec![],
                sensitivity: 0.4,
                vad_model: None,
            },
        ];
        for block in [
            noise(32_000, 0.002),
            noise(24_000, 0.3),
            noise(40_000, 0.002),
        ] {
            for c in block.chunks(4000) {
                msgs.push(ToWorker::Audio { pcm: c.to_vec() });
            }
        }
        msgs.push(ToWorker::HandsFree {
            enabled: false,
            lang: None,
            keywords: vec![],
            sensitivity: 0.4,
            vad_model: None,
        });
        let out = run(&msgs);
        assert!(out.contains(&FromWorker::SpeechStart));
        assert!(out.contains(&FromWorker::SpeechEnd));
        // Fake engine says "N samples, kw=K": no wake phrase, so no WakeWord / Utterance.
        assert!(!out.iter().any(|m| matches!(
            m,
            FromWorker::WakeWord { .. } | FromWorker::Utterance { .. }
        )));
    }

    #[test]
    fn transcribe_before_load_is_an_error() {
        let out = run(&[ToWorker::Transcribe {
            id: 5,
            pcm: vec![],
            lang: None,
            keywords: vec![],
            word_ts: false,
        }]);
        assert!(matches!(
            out[0],
            FromWorker::Error {
                id: Some(5),
                code: ErrorCode::NotLoaded,
                ..
            }
        ));
    }

    #[test]
    fn version_mismatch_stops_the_session() {
        let out = run(&[ToWorker::Hello { version: 999 }, ToWorker::Health]);
        assert_eq!(out.len(), 1);
        assert!(matches!(
            out[0],
            FromWorker::Error {
                code: ErrorCode::VersionMismatch,
                ..
            }
        ));
    }

    #[test]
    fn tts_requests_are_rejected() {
        let out = run(&[ToWorker::LoadTts {
            model_dir: "d".into(),
            voice: "v".into(),
        }]);
        assert!(matches!(
            out[0],
            FromWorker::Error {
                code: ErrorCode::BadRequest,
                ..
            }
        ));
    }
}
