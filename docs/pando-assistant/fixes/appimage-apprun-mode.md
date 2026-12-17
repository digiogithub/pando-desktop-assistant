---
created_at: 2026-12-17T13:55:18.214083556Z
updated_at: 2026-12-17T13:55:18.214083556Z
tags:
    - fix
    - ci
    - release
    - linux
---
# Fix: AppImage packaging refused AppRun mode 0744

**What changed**: the Linux release job puts `AppRun-x86_64` (checked by SHA-256) in cargo-packager's cache with mode 0755 before bundling.

**Files**: `.github/workflows/release.yml`, step "Seed AppRun with mode 0755".

**Why**: run 50066304243 (v0.2.0, PDA-T-0173) failed. cargo-packager 0.11.8 downloads AppRun with mode 0764, which ends up as 0744 in the AppDir. The `continuous` linuxdeploy AppImage plugin, updated on 2026-12-01, bundles an appimagetool that refuses scripts other users cannot execute. cargo-packager uses a cached AppRun as is.

**How it was verified**: reproduced locally with an empty tool cache and umask 022 (same error). With the seeded file the AppImage is built, exit code 0, and its AppRun has mode 0755.

**Note**: local builds with an old cached plugin do not show the error. Do not run two AppImage builds at once: they share a temporary folder and one fails with "Failed to clean up cache directory".

Builds on [[pando-assistant/changes/packaging-and-legal.md]].
