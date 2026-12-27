# AGENTS.md — glassalt

Standalone open-source Windows 11 macOS-style `Alt+Tab` window switcher in pure Rust + Win32.
Target budget: **< 3 MB `.exe`**, **< 25 MB private RAM**, **< 5 ms popup latency (P99)**, **~0% idle CPU**.

## Architecture Lock (Hard Constraints)
- **Language & API:** Pure Rust (`stable`, edition 2024, MSRV 1.85+) + `windows` / `windows-sys` **`0.101.0`** (single `windows-core` version in `Cargo.lock`).
- **Rendering:** Resident hidden `HWND` + DirectComposition + Direct2D + DirectWrite + DWM Acrylic (`DWMSBT_TRANSIENTWINDOW`) + `DWMWCP_ROUND` corners + 1-DIP inner stroke. `PerMonitorV2` DPI + `asInvoker` manifest.
- **Input & Indexing:** `WH_KEYBOARD_LL` on a **dedicated minimal thread** (`GetMessageW`/`DispatchMessageW` only — zero COM/IO/rendering/allocations). Event-driven MRU via `EnumWindows` seed + `SetWinEventHook(WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS)`.
- **Icons:** 4-tier async resolver + LRU cache: (1) UWP/MSIX PNG via WIC → (2) `IShellItemImageFactory` → (3) `SHIL_JUMBO` with alpha-bbox crop → (4) `SendMessageTimeoutW(WM_GETICON, 50ms)` / `GetClassLongPtrW`.
- **Forbidden Dependencies:** NO WebView2, NO `tokio`, NO `reqwest`, NO `skia-safe`, NO `egui`/`iced`/`wgpu`/`Slint`, NO network/telemetry/auto-updater, NO taskbar/Start replacement, NO DLL injection.

## Core Wedge (`v0.1.0`)
- Atomic held-`Alt` state machine: `Idle` ↔ `AppCycle` (`Alt+Tab`) ↔ `WindowCycle` (`Alt+~`, physical **scan code `0x29`**, locale-independent). Zero sticky overlay on `Alt+Tab` → `Alt+~`.
- Actions while `Alt` held: `Shift` reverse, `1–9` direct jump, `W` close window (`WM_CLOSE`), `Q` graceful quit app (`WM_CLOSE` to group), `Esc` cancel, arrows/mouse.
- Safety & scoping: `LLKHF_INJECTED` guard, `GetAsyncKeyState(VK_MENU)` stuck-`Alt` recovery, `DWMWA_CLOAKED` + `IVirtualDesktopManager::IsWindowOnCurrentVirtualDesktop` (`only_current_desktop = true`), `SHQueryUserNotificationState` fullscreen bypass (`QUNS_RUNNING_D3D_FULL_SCREEN`) + blacklist.
- CLI flags: `--try` (zero-write side-by-side mode), `--bench` (QPC latency + RAM measurement), `--doctor` (hook/DPI/UIPI diagnostics), `--version`.
- Originality: 100% original code, assets, naming, and layout. Zero copied source, zero fork branding.

## Token & Engineering Discipline
- Output **diffs only** for edits. Never reprint unchanged files. No corporate filler, no unrequested refactors.
- Wrap Win32 handles (`HHOOK`, `HWND`, `HICON`, `HANDLE`) in `Drop` newtypes; clear latched state in panic hook.
- Verify every milestone before reporting:
  ```powershell
  cargo fmt --check
  cargo clippy -- -D warnings
  cargo test
  ```
- Confirm only **one** `windows-core` version in `Cargo.lock` whenever dependencies change.
- Use `context7` (`/microsoft/windows-rs`) when checking unfamiliar Win32/COM API signatures.

## SEO, Trust & Release Rules
- **License:** Dual `MIT OR Apache-2.0`.
- **GitHub Topics:** `windows-11`, `alt-tab`, `window-switcher`, `rust`, `win32`, `macos`.
- **README:** Crisp anti-bloat first line, reproducible `--bench` table, `--try` zero-risk command, honest SmartScreen/SAC/UIPI caveats.
- **CI/Releases:** Build `x86_64-pc-windows-msvc` on GitHub Actions, emit `SHA256SUMS.txt`, link VirusTotal scan per release.
- **Commits:** Clean, single-purpose, PR-ready commits (`feat:`, `fix:`, `chore:`, `docs:`).
