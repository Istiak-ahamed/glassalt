# Contributing to glassalt

Thanks for helping make Windows 11 `Alt+Tab` fast, crisp, and bloat-free.

## Quick Setup

- **OS:** Windows 11 (Build 22621+ recommended for full Acrylic backdrop support)
- **Toolchain:** Rust `stable` (edition `2024`, MSRV `1.85+`) with `x86_64-pc-windows-msvc`
- **Verify locally before opening a PR:**

```powershell
cargo fmt --check
cargo clippy -- -D warnings
cargo test
cargo build --release
```

Test live side-by-side without changing autostart or registry keys:

```powershell
.\target\release\glassalt.exe --try
```

## Architecture Map

| Module | Responsibility |
| --- | --- |
| `src/hook.rs` | Dedicated minimal `WH_KEYBOARD_LL` thread (`GetMessageW` / `DispatchMessageW` only — zero COM/IO/rendering) |
| `src/state.rs` | Pure-Rust held-`Alt` state machine (`Idle` ↔ `AppCycle` ↔ `WindowCycle`), 100% unit-testable |
| `src/windows.rs` | Event-driven MRU window index (`EnumWindows` seed + `SetWinEventHook` + `IsWindow` prune) & app grouping |
| `src/icons.rs` | 4-tier async high-DPI icon resolver + LRU cache (UWP PNG → `IShellItemImageFactory` → `SHIL_JUMBO` → `WM_GETICON`) |
| `src/overlay.rs` | Resident DirectComposition + Direct2D + DirectWrite Acrylic glass overlay & shared Liquid Glass primitives |
| `src/settings.rs` | Frameless Liquid Glass Settings card with live updates |
| `src/tray.rs` | Native `Shell_NotifyIconW` system tray icon, menu, and dark-glass Welcome card |
| `src/config.rs` | Zero-dep `%APPDATA%\glassalt\settings.json` persistence + `HKCU\...\Run` startup toggle |
| `src/actions.rs` | `WM_CLOSE`, `AttachThreadInput` focus switching, fullscreen bypass, blacklist, and `--doctor` |
| `src/bench.rs` | `--bench` QPC latency + `GetProcessMemoryInfo` + binary size reporter |

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the full input-to-frame pipeline.

## Hard Constraints

- Keep the binary tiny (**< 3 MB**, currently ~`0.35 MB`) and strictly offline — no WebView2, `tokio`, `reqwest`, `skia-safe`, `egui`/`iced`/`wgpu`, telemetry, or DLL injection.
- Use a single `windows-core` version in `Cargo.lock` (`windows` / `windows-sys` `0.101.0`).
- Wrap Win32 handles (`HHOOK`, `HWND`, `HICON`, `HANDLE`) in RAII `Drop` guards.
- Keep commits focused and PR-ready (`feat:`, `fix:`, `docs:`, `chore:`).

## Good First Issues / Starter Ideas

1. **Mouse click selection** inside the switcher strip (click any icon tile to switch directly to that app/window).
2. **Configurable blacklist** loaded from `%APPDATA%\glassalt\settings.json` (in addition to `DEFAULT_BLACKLIST_EXES`).
3. **Optional `merge_browser_profiles` toggle** for grouping separate Chrome/Edge profile windows together.
4. **Custom font/DPI audit** on mixed-DPI multi-monitor setups (100% + 150%/175%).
5. **Winget / Scoop package manifest** automation in CI after tagged releases.

## Workflow

1. Fork or branch from `main` (e.g. `feat/click-to-switch`).
2. Keep diffs minimal and add pure-Rust unit tests where possible.
3. Run `cargo fmt --check`, `cargo clippy -- -D warnings`, and `cargo test`.
4. Open a PR describing what changed and how you tested it on Windows 11.
