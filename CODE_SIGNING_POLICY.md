# Code Signing Policy (Draft)

`glassalt` is an open-source Windows 11 window switcher licensed under `MIT OR Apache-2.0`.

## Signing Status
- Current builds (`v0.1.x`) are **unsigned** and built exclusively via public GitHub Actions (`.github/workflows/release.yml`).
- Every release publishes `SHA256SUMS.txt` and a VirusTotal scan link.
- A SignPath Foundation open-source code-signing application is planned/pending; we will not label releases as signed until signing is live.

## Roles & Controls
- **Authors / Reviewers:** Repository maintainers with GitHub MFA enabled.
- **Build System:** Reproducible builds from tagged commits on `main` via GitHub Actions (`x86_64-pc-windows-msvc`).
- **Privacy & Network:** Zero telemetry, zero analytics, zero auto-updater, and zero outbound network calls in `v0.1.0`.
