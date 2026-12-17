# 0010 · Speaker embeddings run in `pando-stt` on `tract-onnx`

- **Status:** accepted (2026-12-17, project owner)
- **Date:** 2026-12-17
- **Deciders:** project owner, claude@pando-assistant
- **Refs:** [0005](0005-sherpa-onnx-single-onnx-runtime.md), [0007](0007-espeak-ng-gpl-isolated-tts-worker.md), [`docs/speaker-eval/README.md`](../speaker-eval/README.md)

## Context

Pando Pal, a client of our voice workers, must ignore voice commands from anyone but the
enrolled user. It links no ML runtime, so the worker has to turn audio into a speaker vector.

- The feature must work in the default `pando-stt` that the installers ship. That build has no
  ONNX Runtime: prebuilt sherpa-onnx embeds espeak-ng (ADR 0007), and the TTS-off source build
  aborts unless it is compiled with GCC 11 (see `scripts/build-sherpa-stt.sh`).
- ADR 0005 routes every ONNX model through sherpa-onnx, to avoid two ONNX Runtimes in one binary.
- A prototype ran CAM++ (3D-Speaker, 28 MB, Apache-2.0) on `tract-onnx`, a pure-Rust engine. Its
  vectors match ONNX Runtime with Kaldi features (cosine 1.0000 on 40 clips) and 3 s of audio
  take about 55 ms on a desktop CPU.

## Decision

We will compute speaker embeddings in `pando-stt` with `tract-onnx`, always compiled in. This is
an exception to ADR 0005 for this one model; everything else in 0005 stands.

- The worker only turns audio into a vector. It stores and compares nothing.
- The features are our own Kaldi-compatible filterbank (`pando_stt::speaker::Fbank`), checked
  against a reference. Vectors from sherpa-onnx's extractor are not comparable with ours.
- Voice protocol v3 adds `LoadSpeaker`, `Embed`, `SpeakerReady` and `Embedding`. Workers still
  accept v2 clients.
- The model is an optional download (`campplus-sv-zh-en`), not part of the installers, and the
  app's first run does not ask for it.
- The workspace minimum Rust version becomes 1.91, which `tract-onnx` 0.23 needs.

## Consequences

- No second ONNX Runtime and no GPL code in `pando-stt`; no native library to fetch.
- The Linux release binary of `pando-stt` grows from 1.5 MB to 36 MB, and its build is slower. `tract-linalg` compiles assembly kernels, so the macOS
  and Windows (`gnullvm`) builds must be checked before a release: only Linux x86_64 was tried.
- The check is a filter, not authentication: a recording of the user passes.
- Revisit if sherpa-onnx with TTS off becomes part of the default build.

## Alternatives considered

| Option | Why not |
|---|---|
| sherpa-onnx speaker extractor | Not in the default build; its source build needs GCC 11 |
| `ort` | A second ONNX Runtime when the `parakeet` or `silero-vad` features are on |
| A separate `pando-speaker` worker | One more process and binary to sign for the same result |
