<p align="center">
  <img src="docs/banner.png" width="100%" alt="glassalt — macOS-style Liquid Glass Alt+Tab switcher for Windows 11" />
</p>

<p align="center">
  <a href="https://github.com/Istiak-ahamed/glassalt/releases/latest"><img src="https://img.shields.io/github/v/release/Istiak-ahamed/glassalt?label=release&color=16161A" alt="Latest release v0.2.1" /></a>
  <img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue" alt="License MIT OR Apache-2.0" />
  <img src="https://img.shields.io/badge/platform-Windows%2011-0078D4" alt="Platform Windows 11" />
  <img src="https://img.shields.io/badge/binary-0.35%20MB-16a34a" alt="Binary size 0.35 MB" />
  <img src="https://img.shields.io/badge/language-Rust-dea584" alt="Written in Rust" />
</p>

<p align="center">
  <a href="#demo">Demo</a> ·
  <a href="#features">Features</a> ·
  <a href="#quick-install">Install</a> ·
  <a href="#benchmarks">Benchmarks</a> ·
  <a href="#keyboard-shortcuts">Shortcuts</a> ·
  <a href="CONTRIBUTING.md">Contributing</a> ·
  <a href="docs/ARCHITECTURE.md">Architecture</a>
</p>

**`glassalt` is a tiny (`0.35 MB`), sub-millisecond Windows 11 `Alt+Tab` replacement and macOS-style window switcher built in pure Rust + Win32.**

No WebView2. No Electron. No taskbar replacement. No background service. No account. No telemetry.

With multiple browser, terminal, and editor windows open, Windows 11 flattens everything into a crowded thumbnail wall — and 24H2 removed the classic-icon `AltTabSettings` registry toggle. `glassalt` gives you **app-grouped `Alt+Tab`**, atomic **`Alt+~` window cycling** (layout-independent scan code `0x29`), and native **Liquid Glass Acrylic** rendering via DirectComposition — while leaving your taskbar completely untouched.

## Demo

<p align="center">
  <img src="docs/demo.gif" width="820" alt="glassalt animated demo showing Alt+Tab app switching, Alt+~ multi-window cycling, and Dark to Light Liquid Glass theme toggle" />
</p>

| Dark Liquid Glass | Light Liquid Glass |
| --- | --- |
| <img src="docs/demo-dark.png" width="100%" alt="glassalt Dark Liquid Glass Alt+Tab switcher bar and live Settings panel on Windows 11" /> | <img src="docs/demo-light.png" width="100%" alt="glassalt Light Liquid Glass Alt+Tab switcher bar and Welcome controls card on Windows 11" /> |

## Features

- **Native Liquid Glass Acrylic:** Real Windows 11 DWM Acrylic blur with rounded corners (`DWMWCP_ROUND`), top-edge inner sheen, directional specular rim highlights, and Dark / Light themes.
- **Sub-Millisecond Latency:** Pre-warmed resident `HWND` + DirectComposition swap chain — **`0.593 ms` P50 / `1.391 ms` P99** popup latency.
- **Tiny Single Binary:** **`0.35 MB` standalone `.exe`** (`v0.2.x` with embedded multi-res icon, Settings panel, and JSON config), zero extra DLLs.
- **Atomic `Alt+Tab` → `Alt+~` / `↓` Chaining:** Switch grouped apps with `Alt+Tab`, then drill straight into same-app windows with `Alt+~` (scan code `0x29`) or `↓` without releasing `Alt`.
- **Live Settings Panel:** Right-click the tray icon → **Settings…** to toggle **Theme**, **Glass Clearness**, **Edge Specular Glow**, **Bottom Hint Bar**, **1–9 Number Chips**, and **Launch at Startup** live (no restart needed).
- **4-Tier High-DPI Icon Resolver:** Off-thread async worker with LRU cache — UWP/MSIX `AppxManifest` PNG via WIC → `IShellItemImageFactory` → `SHIL_JUMBO` with alpha-bbox crop → `SendMessageTimeoutW(WM_GETICON, 50 ms)`.
- **Realtime Window Index:** Event-driven MRU tracking via `SetWinEventHook` + live `IsWindow` prune so grouped window-count dots always match open windows.
- **Fullscreen Game Bypass:** Passes `Alt+Tab` straight through on exclusive Direct3D fullscreen (`QUNS_RUNNING_D3D_FULL_SCREEN`) and blacklisted apps/classes.
- **Zero Telemetry & Zero Bloat:** Strictly offline, pure Rust + `windows` / `windows-sys` `0.101.0`, zero WebView2, zero `tokio`, zero `reqwest`.

## Quick Install

Install cleanly into `%LOCALAPPDATA%\glassalt` with a Start Menu shortcut (builds locally when Cargo is installed):

```powershell
powershell -ExecutionPolicy Bypass -File scripts\install.ps1 -Launch
```

To uninstall completely (add `-KeepSettings` to preserve `%APPDATA%\glassalt\settings.json`):

```powershell
powershell -ExecutionPolicy Bypass -File scripts\uninstall.ps1
```

### Try It Zero-Risk (`--try`)

```powershell
.\glassalt.exe --try
```

`--try` writes zero registry keys, skips autostart, and prints controls in the console. Press `Ctrl+C` or use the tray menu to exit and unhook cleanly.

### Diagnostics & Benchmarks

```powershell
.\glassalt.exe --doctor   # Windows build, DPI/monitors, D3D11 backend, UIPI, hook probe
.\glassalt.exe --bench    # 100-iteration QPC latency + RAM + binary size report
```

## Benchmarks

Measured on Windows 11 (build `26300`), release build (`opt-level = "z"`, `lto = "fat"`, stripped):

| Metric | Measured | Notes |
| --- | --- | --- |
| Binary size (`v0.1.0` core) | `0.28 MB` (`291,840` bytes) | Standalone `.exe`, zero extra DLLs |
| Binary size (`v0.2.0+` full) | `0.35 MB` (`370,176` bytes) | Includes embedded `.ico`, Settings panel & Liquid Glass |
| Private RAM (idle / post-bench) | `1.69 MB` / `18.29 MB` | Reproduce via `glassalt.exe --bench` |
| Working set (idle / post-bench) | `8.76 MB` / `40.73 MB` | Reported by `GetProcessMemoryInfo` |
| Popup latency (P50 / P95 / P99) | `0.593 ms` / `1.176 ms` / `1.391 ms` | Hook callback → DirectComposition commit (100 runs) |

## Keyboard Shortcuts

While holding `Alt`:

| Key | Action |
| --- | --- |
| `Alt + Tab` / `Shift + Tab` | Cycle grouped apps (forward / reverse) |
| `Alt + ~` (scan code `0x29`) | Cycle windows of the selected app (chains straight from `Alt+Tab`) |
| `↓` / `↑` | Expand app group into windows / return to app list |
| `1–9` | Jump directly to item #1–9 |
| `W` | Close selected window gracefully (`WM_CLOSE`) |
| `Q` | Quit selected app group gracefully (`WM_CLOSE`) |
| `Esc` | Cancel without switching |
| `← / →` | Move selection |

## Honest Caveats

- **Unsigned (for now):** Prebuilt releases are compiled exclusively on public GitHub Actions with `SHA256SUMS.txt`. A SignPath Foundation open-source code-signing application is planned/pending — see [CODE_SIGNING_POLICY.md](CODE_SIGNING_POLICY.md). Verify with `Get-FileHash`, or build locally via `scripts/install.ps1` to avoid SmartScreen / Smart App Control prompts completely.
- **Admin/Elevated windows (UIPI):** Standard mode (`asInvoker`) cannot intercept keys or switch *away* from focused elevated windows (e.g., Task Manager, Admin Terminal).
- **Fullscreen games:** Automatically bypassed when `SHQueryUserNotificationState` reports `QUNS_RUNNING_D3D_FULL_SCREEN`, plus a built-in shell/RDP/VM blacklist.
- **Virtual desktops:** Scoped to the current virtual desktop by default (`IVirtualDesktopManager::IsWindowOnCurrentVirtualDesktop`).

## Contributing

Contributions are welcome! Check [CONTRIBUTING.md](CONTRIBUTING.md) for local setup, PR workflow, and starter ideas, read [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the internals map, or browse open [`good first issue`](https://github.com/Istiak-ahamed/glassalt/labels/good%20first%20issue) tasks.

## License

Dual-licensed under [MIT](LICENSE-MIT) OR [Apache-2.0](LICENSE-APACHE).
