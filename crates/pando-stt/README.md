# pando-stt

STT worker process (ADR 0007): Whistle STT via libneedle, VAD, wake word. Must not link prebuilt sherpa-onnx.
Speaks `voice-proto` over stdio.

It also turns audio into speaker embeddings (`LoadSpeaker`, `Embed`; protocol v3) with a CAM++ model on
`tract-onnx` (ADR 0010). The worker stores and compares nothing: the client keeps the enrolment and
takes the dot product. To pick a threshold see [`docs/speaker-eval`](../../docs/speaker-eval/README.md).
