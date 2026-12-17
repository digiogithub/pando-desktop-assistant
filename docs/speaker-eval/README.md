# Speaker embedding evaluation

`speaker-eval` (crate `pando-stt`) runs the production embedding code ([ADR 0010](../adr/0010-speaker-embedding-tract.md))
over a list of clips and prints how well a threshold separates one speaker from the others. Use it
to pick the threshold of a client. No audio is committed.

```bash
cargo run -p models --bin pando-models -- download campplus-sv-zh-en
cargo run --release -p pando-stt --bin speaker-eval -- \
    --list clips.tsv --model <models dir>/campplus-sv-zh-en/campplus_sv_zh_en_16k.onnx \
    --seconds 3 --enrol 6
```

`clips.tsv` has one clip per line, `speaker<TAB>path.wav` (16 kHz). For each speaker the tool averages
`--enrol` clips and scores the remaining ones, and everybody else's, against that average.

## Results, 2026-12-17

Multilingual LibriSpeech Spanish test (CC-BY-4.0): 200 clips, 20 speakers, 6 enrolment clips of the
same length as the tested ones. Linux x86_64 desktop.

| Audio | Equal error rate | At 0.45: user rejected / other accepted | At 0.50 | At 0.55 | Median time |
|---|---|---|---|---|---|
| 1.5 s | 1.0 % | 1.8 % / 0.3 % | 3.5 % / 0.0 % | 6.0 % / 0.0 % | 33 ms |
| 3 s | 0.3 % | 0.0 % / 0.7 % | 0.4 % / 0.1 % | 0.8 % / 0.0 % | 62 ms |

Start at **0.50**. These figures are optimistic: the clips are clean audiobook speech, and a speaker's
clips often share book and microphone. Calibrate with the real microphone and room.

The model loads in about 0.7 s and the worker then uses about 96 MB of memory (speaker model only).
