<p align="center">
  <img src="docs/banner.png" width="100%" alt="glassalt banner" />
</p>

<p align="center">
  <a href="https://github.com/Istiak-ahamed/glassalt/releases">Releases</a> ·
  <a href="#demo">Demo</a> ·
  <a href="#measured-footprint">Benchmarks</a> ·
  <a href="#try-it-zero-risk---try">Try It</a> ·
  <a href="CODE_SIGNING_POLICY.md">Code Signing Policy</a> ·
  <strong>MIT OR Apache-2.0</strong>
</p>

**macOS-style `Alt+Tab` and `Alt+~` window switching for Windows 11 — one native Rust `.exe`.**

No WebView2. No taskbar replacement. No background service. No account. No telemetry.

## Demo

<p align="center">
  <img src="docs/demo.gif" width="800" alt="glassalt demo: Alt+Tab, Alt+~ multi-window expansion, and Dark/Light Liquid Glass themes" />
</p>

| Dark Liquid Glass | Light Liquid Glass |
| --- | --- |
| <img src="docs/demo-dark.png" width="100%" alt="glassalt Dark Liquid Glass switcher and Settings panel" /> | <img src="docs/demo-light.png" width="100%" alt="glassalt Light Liquid Glass switcher and Welcome card" /> |

## Why Not Default Windows Alt+Tab?

With multiple browser, terminal, and editor windows open, Windows 11 flattens everything into a crowded thumbnail wall — and 24H2 removed the classic-icon registry toggle. `glassalt` groups windows by app with crisp native icons, chains directly from `Alt+Tab` into `Alt+~` (scan code `0x29`) without releasing `Alt`, and leaves your taskbar untouched.

## Measured Footprint (Windows 11 build 26300, release build)

| Metric | `glassalt` v0.1.0 | Notes |
| --- | --- | --- |
| Binary size | `0.28 MB` (`291,840` bytes) | Single standalone `.exe`, zero extra DLLs |
| Private RAM (idle / post-bench) | `1.69 MB` / `18.29 MB` | Reproduce via `glassalt.exe --bench` |
| Working set (idle / post-bench) | `8.76 MB` / `40.73 MB` | Reported by `GetProcessMemoryInfo` |
| Popup latency (P50 / P95 / P99) | `0.593 ms` / `1.176 ms` / `1.391 ms` | Hook callback → DirectComposition commit (100 runs) |

```powershell
.\glassalt.exe --bench
```

## Try It Zero-Risk (`--try`)

```powershell
.\glassalt.exe --try
```

`--try` writes zero registry keys, skips autostart, and creates zero files. Delete the `.exe` to uninstall completely.

## Keybindings (while holding `Alt`)

| Key | Action |
| --- | --- |
| `Alt + Tab` / `Shift` | Cycle grouped apps (forward / reverse) |
| `Alt + ~` (scan code `0x29`) | Cycle windows of the selected app (chains straight from `Alt+Tab`) |
| `1–9` | Jump directly to item #1–9 |
| `W` | Close selected window |
| `Q` | Quit selected app gracefully (`WM_CLOSE`) |
| `Esc` | Cancel without switching |
| `← / → / Click` | Move selection / switch via mouse |

## Trust, SmartScreen & Honest Caveats (`v0.1.0`)

- **Unsigned (for now):** Built strictly on public GitHub Actions (`SHA256SUMS.txt` attached; VirusTotal scan linked in every release). Verify with `Get-FileHash`, or build locally with `cargo build --release`. See [CODE_SIGNING_POLICY.md](CODE_SIGNING_POLICY.md).
- **Smart App Control (SAC):** Fresh Windows 11 installs enforcing SAC block unsigned `.exe` files until signed builds ship.
- **Admin/Elevated windows (UIPI):** Standard mode (`asInvoker`) cannot switch *away* from focused elevated windows.
- **Fullscreen games:** Automatically bypassed via `SHQueryUserNotificationState` + optional blacklist.
- **Virtual desktops:** Scoped to the current desktop by default (`only_current_desktop = true`).

## License

Dual-licensed under [MIT](LICENSE-MIT) OR [Apache-2.0](LICENSE-APACHE).
