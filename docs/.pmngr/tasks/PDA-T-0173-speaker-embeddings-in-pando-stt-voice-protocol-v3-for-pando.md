---
id: PDA-T-0173
type: task
title: Speaker embeddings in pando-stt (voice protocol v3) for Pando Pal
status: in_progress
priority: medium
assignees: [claude]
author: mcp
labels: [voice-in, pando-client]
created: 2026-12-17T12:42:50Z
updated: 2026-12-17T12:43:51Z
started: 2026-12-17T12:43:51Z
---

## Description

Pando Pal must ignore voice commands from anyone but the enrolled user. `pando-stt` turns audio into a speaker vector; Pal keeps the enrolment and compares. Approved by the project owner on 2026-12-17. See ADR 0010.

Separate commit in the same branch: `pando-client` can ask Pando to keep explicit approval for dangerous commands while a session is on auto-approve.

## Acceptance Criteria

- Protocol v3 adds `LoadSpeaker`, `Embed`, `SpeakerReady` and `Embedding`; v2 clients keep working.
- The default `pando-stt` build computes embeddings with no ONNX Runtime and no GPL code.
- The model is an optional verified download and the app's first run does not ask for it.
- 3 s of audio take less than 150 ms on a desktop CPU.
- `speaker-eval` reports rates per threshold.

## Notes

Pending before a release: macOS and Windows (`gnullvm`) builds, and threshold calibration with a real microphone. The Linux `pando-stt` binary grows from 1.5 MB to 36 MB.
