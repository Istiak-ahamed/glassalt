# Architecture Overview

`glassalt` is designed around a strict latency and footprint budget: **< 3 MB `.exe`** (`0.35 MB` measured), **< 25 MB private RAM**, **< 5 ms P99 popup latency** (`1.391 ms` measured), and **~0% idle CPU**.

## Pipeline: Keystroke → Glass Frame

```text
WH_KEYBOARD_LL thread (src/hook.rs)
  │  GetMessageW / DispatchMessageW only (zero COM, IO, or rendering)
  │  Ignores LLKHF_INJECTED & private dwExtraInfo tag
  │  GetAsyncKeyState(VK_MENU) stuck-Alt recovery
  ▼
Pure-Rust StateMachine (src/state.rs)
  │  Idle ↔ AppCycle (Alt+Tab) ↔ WindowCycle (Alt+~ scan code 0x29 / ↓)
  │  Non-blocking SyncSender::try_send(UiEvent)
  ▼
Main UI thread (src/main.rs)
  ├─ Fullscreen / blacklist gate (src/actions.rs)
  │    QUNS_RUNNING_D3D_FULL_SCREEN + shell/RDP/VM blacklist
  ├─ Live MRU WindowIndex (src/windows.rs)
  │    EnumWindows seed + SetWinEventHook (WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS)
  │    DWMWA_CLOAKED + IVirtualDesktopManager current-desktop filter
  │    Deterministic grouping: PKEY_AppUserModel_ID → normalized exe path
  ├─ Off-thread IconResolver (src/icons.rs)
  │    Worker thread + LRU cache keyed by (group_key, target_px)
  │    UWP PNG (WIC) → IShellItemImageFactory → SHIL_JUMBO (bbox crop) → WM_GETICON (50 ms)
  └─ Resident GlassOverlay (src/overlay.rs)
       Pre-warmed hidden HWND (WS_POPUP | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP)
       SetWindowCompositionAttribute (ACCENT_ENABLE_ACRYLICBLURBEHIND) + DWMWCP_ROUND
       Direct2D + DirectWrite + DXGI flip swap chain → DirectComposition Commit()
```

## Shared Liquid Glass Surface Primitives

The switcher overlay (`src/overlay.rs`), Settings card (`src/settings.rs`), and Welcome card (`src/tray.rs`) all share:

- `apply_acrylic_backdrop_themed(hwnd, theme, clearness)` — applies dark/light Acrylic tint via `SetWindowCompositionAttribute` (with `DWMSBT_TRANSIENTWINDOW` fallback).
- `draw_liquid_glass_panel(ctx, w, h, radius, cfg)` — top-edge inner sheen gradient + directional `ID2D1LinearGradientBrush` specular rim.
- `draw_specular_pill(ctx, rect, radius, cfg)` — lifted frosted pill with directional highlight stroke.
- `draw_brand_mark(ctx, x, y, size)` — crisp overlapping glass panes mark.

## Dialogs & Non-Reentrancy

Right-click menu actions in `src/tray.rs` (`Settings…`, `Open Startup Welcome / Controls`) never run nested modal loops inside `tray_wnd_proc`. They set atomic request flags consumed at the top level of `src/main.rs`, which resets hook state, hides the switcher overlay, runs the dialog with retained DirectComposition resources, and drains stale events before resuming.

## Safety & Crash Hygiene

- All Win32 handles (`HHOOK`, `HWINEVENTHOOK`, `HWND`, `HICON`, `HBITMAP`, `HANDLE`) are wrapped in RAII `Drop` guards.
- A panic hook clears latched hook state via `HookHandle::request_reset()`.
- Closing/quitting apps always posts `WM_CLOSE` (never `TerminateProcess`) so unsaved-work prompts fire normally.
- Because `glassalt` never hides Explorer's taskbar, even a forced `taskkill /F` leaves Windows fully operable.
