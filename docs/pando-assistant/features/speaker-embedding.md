---
created_at: 2026-12-17T12:43:51.243691696Z
updated_at: 2026-12-17T12:43:51.243691696Z
tags:
    - feature
    - voice
    - protocol
---
# Speaker embeddings in `pando-stt` (PDA-T-0173)

Branch `task/speaker-embedding`, 2026-12-17. Requested by Pando Pal, approved by the project owner.

## What changed

- Voice protocol v3: `ToWorker::LoadSpeaker { model_path }`, `ToWorker::Embed { id, pcm }`, `FromWorker::SpeakerReady { dim }`, `FromWorker::Embedding { id, vector }`. Workers accept v2 and v3 clients and answer `Hello` with the negotiated version.
- `pando-stt` computes L2-normalised speaker vectors (192 values) with CAM++ on `tract-onnx`. It stores and compares nothing: the client keeps the enrolment.
- The model `campplus-sv-zh-en` (28 MB, Apache-2.0) is an optional download; the app's first run skips models of kind `speaker`.
- New tool `speaker-eval` prints the error rates per threshold.
- Minimum Rust version is 1.91 (needed by `tract-onnx` 0.23).
- Separate commit: `pando-client` gains `set_auto_approve_with`, which can ask Pando to keep explicit approval for dangerous commands. `explicit_approval: None` in the answer means the server does not report it: treat the session as not protected.

## Files and symbols

- `crates/voice-proto/src/lib.rs`: `PROTOCOL_VERSION`, `MIN_PROTOCOL_VERSION`, `SPEAKER_VERSION`, `negotiate`
- `crates/pando-stt/src/speaker.rs`: `Fbank`, `OnnxSpeaker`, `SpeakerEmbedder`; `src/server.rs`: `serve`; `src/bin/speaker_eval.rs`
- `crates/pando-tts/src/server.rs`: rejects the new messages
- `crates/models/models.toml`, `crates/app/src/firstrun/store.rs`
- `crates/pando-client/src/chat.rs`: `AutoApprove`, `set_auto_approve_with`

## Why

Pal must ignore voice commands from anyone but the enrolled user, and it links no ML runtime. Runtime choice: [[adr/0010-speaker-embedding-tract.md]], an exception to [[adr/0005-sherpa-onnx-single-onnx-runtime.md]].

## How it was verified

- Unit tests of the voice crates, `models` and `pando-client`; first-run tests of the app; clippy on those voice and client crates; `cargo deny` (licences, bans, sources); `check-deps`. No `espeak_` symbols in the Linux binary.
- Features match kaldi-native-fbank (fixture test). Prototype vectors matched ONNX Runtime (cosine 1.0000, 40 clips).
- Real worker over stdio: 3 s of audio in 57 to 59 ms; a v2 `Hello` is answered with v2.
- Spanish audiobook clips, threshold 0.50: 1.5 s rejects the user 3.5 % and accepts others 0.0 %; 3 s 0.4 % and 0.1 %. See `docs/speaker-eval/README.md`.

## Not done

- macOS and Windows builds, and calibration with a real microphone.
- `set_auto_approve_with` was tested against a mock, not a live Pando.
- The Linux `pando-stt` release binary grows from 1.5 MB to 36 MB.
