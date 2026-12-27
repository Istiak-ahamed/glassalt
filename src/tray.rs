//! Minimal native Win32 `Shell_NotifyIconW` system tray icon with right-click menu
//! and custom frameless dark-Acrylic welcome card (no `MessageBoxW`).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_ROUNDED_RECT, D2D1CreateFactory, ID2D1Bitmap1,
    ID2D1Device, ID2D1DeviceContext, ID2D1Factory1,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_PRESENT, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice, IDXGIFactory2, IDXGISurface, IDXGISwapChain1,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HBRUSH, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, ValidateRect,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, HICON, HWND_TOPMOST, IDI_APPLICATION, LoadIconW, MF_GRAYED,
    MF_SEPARATOR, MF_STRING, MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SW_SHOW, SWP_SHOWWINDOW,
    SetForegroundWindow, SetWindowPos, ShowWindow, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenu, TranslateMessage, WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_KEYDOWN,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONUP, WNDCLASSW,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{HSTRING, Interface, PCWSTR, w};

use crate::config::{self, Theme};
use crate::hook::HookHandle;
use crate::overlay::{
    RectF, apply_acrylic_backdrop, draw_brand_mark, draw_liquid_glass_panel, draw_specular_pill,
};

const WM_TRAY_ICON: u32 = WM_APP + 42;
const TRAY_ICON_ID: u32 = 1;

const CMD_TOGGLE_PAUSE: u32 = 1001;
const CMD_SETTINGS: u32 = 1002;
const CMD_WELCOME: u32 = 1003;
const CMD_EXIT: u32 = 1004;

const CARD_W_DIP: f32 = 420.0;
const CARD_H_DIP: f32 = 304.0;
const BTN_X_DIP: f32 = 148.0;
const BTN_Y_DIP: f32 = 228.0;
const BTN_W_DIP: f32 = 124.0;
const BTN_H_DIP: f32 = 36.0;

static CLASS_REGISTERED: OnceLock<()> = OnceLock::new();
static WELCOME_CLASS_REGISTERED: OnceLock<()> = OnceLock::new();
static EXIT_REQUESTED: AtomicBool = AtomicBool::new(false);
static SETTINGS_REQUESTED: AtomicBool = AtomicBool::new(false);
static WELCOME_REQUESTED: AtomicBool = AtomicBool::new(false);
static WELCOME_OPEN: AtomicBool = AtomicBool::new(false);
static WELCOME_DISMISSED: AtomicBool = AtomicBool::new(false);
static WELCOME_BTN_HOVER: AtomicBool = AtomicBool::new(false);
static WELCOME_NEEDS_PAINT: AtomicBool = AtomicBool::new(false);
static WELCOME_DPI_SCALE: AtomicU32 = AtomicU32::new(100);

/// RAII handle owning the system tray icon and its hidden message window.
pub struct TrayIcon {
    hwnd: HWND,
    nid: NOTIFYICONDATAW,
}

impl TrayIcon {
    /// Creates the hidden message window and registers the system tray icon.
    pub fn create() -> Result<Self, String> {
        let class_name = w!("glassalt_tray_class");
        EXIT_REQUESTED.store(false, Ordering::Release);

        // SAFETY: Registering the tray message-window class once and adding a tray icon.
        unsafe {
            let hinstance = GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))?;
            CLASS_REGISTERED.get_or_init(|| {
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(tray_wnd_proc),
                    hInstance: hinstance.into(),
                    lpszClassName: class_name,
                    ..Default::default()
                };
                RegisterClassW(&wc);
            });

            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class_name,
                w!("glassalt tray"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance.into()),
                None,
            )
            .map_err(|e| format!("CreateWindowExW(tray) failed: {e}"))?;

            let icon: HICON = LoadIconW(
                Some(hinstance.into()),
                PCWSTR(std::ptr::without_provenance(1)),
            )
            .or_else(|_| LoadIconW(None, IDI_APPLICATION))
            .unwrap_or_default();
            let mut nid = NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: TRAY_ICON_ID,
                uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                uCallbackMessage: WM_TRAY_ICON,
                hIcon: icon,
                ..Default::default()
            };

            let tip = format!("glassalt v{}", env!("CARGO_PKG_VERSION"));
            for (dst, ch) in nid.szTip.iter_mut().zip(tip.encode_utf16()) {
                *dst = ch;
            }

            if !Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
                let _ = DestroyWindow(hwnd);
                return Err("Shell_NotifyIconW(NIM_ADD) failed".to_owned());
            }

            Ok(Self { hwnd, nid })
        }
    }

    /// Returns `true` after the user clicks **Exit glassalt** in the tray menu.
    #[must_use]
    pub fn exit_requested() -> bool {
        EXIT_REQUESTED.load(Ordering::Acquire)
    }

    /// Consumes a pending **Settings…** menu request so the dialog runs outside `tray_wnd_proc`.
    #[must_use]
    pub fn take_settings_request() -> bool {
        SETTINGS_REQUESTED.swap(false, Ordering::AcqRel)
    }

    /// Consumes a pending **Welcome / Controls** request so the dialog runs outside `tray_wnd_proc`.
    #[must_use]
    pub fn take_welcome_request() -> bool {
        WELCOME_REQUESTED.swap(false, Ordering::AcqRel)
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        // SAFETY: Removing the icon and destroying the message window we own.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &self.nid);
            if !self.hwnd.is_invalid() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

/// Shows the custom frameless dark-Acrylic welcome card.
/// Dismisses cleanly on **Got it** click, `Enter`, `Esc`, or window close.
pub fn show_welcome_dialog() {
    if WELCOME_OPEN.swap(true, Ordering::AcqRel) {
        return;
    }
    WELCOME_DISMISSED.store(false, Ordering::Release);
    WELCOME_BTN_HOVER.store(false, Ordering::Release);
    WELCOME_NEEDS_PAINT.store(false, Ordering::Release);

    if let Err(err) = run_welcome_card() {
        eprintln!("glassalt welcome card error: {err}");
    }
    WELCOME_OPEN.store(false, Ordering::Release);
}

/// Holds DirectComposition, DXGI, Direct2D, and DirectWrite objects alive for
/// the entire lifetime of the welcome card window so the visual tree stays bound.
struct WelcomeResources {
    _d3d_device: ID3D11Device,
    dcomp_device: IDCompositionDevice,
    _dcomp_target: IDCompositionTarget,
    _dcomp_root: IDCompositionVisual,
    swap_chain: IDXGISwapChain1,
    ctx: ID2D1DeviceContext,
    _target_bmp: ID2D1Bitmap1,
    title_fmt: IDWriteTextFormat,
    sub_fmt: IDWriteTextFormat,
    center_fmt: IDWriteTextFormat,
    small_fmt: IDWriteTextFormat,
}

impl WelcomeResources {
    fn create(hwnd: HWND, width_px: u32, height_px: u32) -> Result<Self, String> {
        // SAFETY: Standard D3D11 + DComp + D2D + DirectWrite setup for the welcome card.
        unsafe {
            let mut d3d_device: Option<ID3D11Device> = None;
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
            if D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                windows::Win32::Foundation::HMODULE::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&raw mut d3d_device),
                None,
                None,
            )
            .is_err()
            {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_WARP,
                    windows::Win32::Foundation::HMODULE::default(),
                    flags,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&raw mut d3d_device),
                    None,
                    None,
                )
                .map_err(|e| format!("welcome D3D11 failed: {e}"))?;
            }
            let d3d_device = d3d_device.ok_or_else(|| "welcome D3D11 returned null".to_owned())?;
            let dxgi_device: IDXGIDevice = d3d_device
                .cast()
                .map_err(|e| format!("cast IDXGIDevice: {e}"))?;
            let d2d_factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                    .map_err(|e| format!("D2D1CreateFactory: {e}"))?;
            let d2d_device: ID2D1Device = d2d_factory
                .CreateDevice(&dxgi_device)
                .map_err(|e| format!("D2D CreateDevice: {e}"))?;
            let ctx: ID2D1DeviceContext = d2d_device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                .map_err(|e| format!("CreateDeviceContext: {e}"))?;

            let dxgi_adapter = dxgi_device
                .GetAdapter()
                .map_err(|e| format!("GetAdapter: {e}"))?;
            let dxgi_factory: IDXGIFactory2 = dxgi_adapter
                .GetParent()
                .map_err(|e| format!("GetParent(IDXGIFactory2): {e}"))?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width_px,
                Height: height_px,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                ..Default::default()
            };
            let swap_chain: IDXGISwapChain1 = dxgi_factory
                .CreateSwapChainForComposition(&dxgi_device, &desc, None)
                .map_err(|e| format!("CreateSwapChainForComposition: {e}"))?;

            let dcomp_device: IDCompositionDevice = DCompositionCreateDevice(&dxgi_device)
                .map_err(|e| format!("DCompositionCreateDevice: {e}"))?;
            let dcomp_target = dcomp_device
                .CreateTargetForHwnd(hwnd, true)
                .map_err(|e| format!("CreateTargetForHwnd: {e}"))?;
            let dcomp_root = dcomp_device
                .CreateVisual()
                .map_err(|e| format!("CreateVisual: {e}"))?;
            dcomp_root
                .SetContent(&swap_chain)
                .map_err(|e| format!("SetContent: {e}"))?;
            dcomp_target
                .SetRoot(&dcomp_root)
                .map_err(|e| format!("SetRoot: {e}"))?;
            dcomp_device
                .Commit()
                .map_err(|e| format!("initial DComp Commit: {e}"))?;

            let surface: IDXGISurface = swap_chain
                .GetBuffer(0)
                .map_err(|e| format!("GetBuffer(0): {e}"))?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..Default::default()
            };
            let target_bmp: ID2D1Bitmap1 = ctx
                .CreateBitmapFromDxgiSurface(&surface, Some(&props))
                .map_err(|e| format!("CreateBitmapFromDxgiSurface: {e}"))?;
            ctx.SetTarget(&target_bmp);

            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|e| format!("DWriteCreateFactory: {e}"))?;
            let display_font = HSTRING::from("Segoe UI Variable Display");
            let text_font = HSTRING::from("Segoe UI Variable Text");
            let locale = HSTRING::from("en-us");

            let title_fmt = dwrite
                .CreateTextFormat(
                    &display_font,
                    None,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    22.0,
                    &locale,
                )
                .map_err(|e| format!("CreateTextFormat(title): {e}"))?;
            let _ = title_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            let _ = title_fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);

            let sub_fmt = dwrite
                .CreateTextFormat(
                    &text_font,
                    None,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    12.5,
                    &locale,
                )
                .map_err(|e| format!("CreateTextFormat(sub): {e}"))?;
            let _ = sub_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            let _ = sub_fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);

            let center_fmt = dwrite
                .CreateTextFormat(
                    &text_font,
                    None,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    12.0,
                    &locale,
                )
                .map_err(|e| format!("CreateTextFormat(center): {e}"))?;
            let _ = center_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            let _ = center_fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);

            let small_fmt = dwrite
                .CreateTextFormat(
                    &text_font,
                    None,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    10.5,
                    &locale,
                )
                .map_err(|e| format!("CreateTextFormat(small): {e}"))?;
            let _ = small_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            let _ = small_fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);

            Ok(Self {
                _d3d_device: d3d_device,
                dcomp_device,
                _dcomp_target: dcomp_target,
                _dcomp_root: dcomp_root,
                swap_chain,
                ctx,
                _target_bmp: target_bmp,
                title_fmt,
                sub_fmt,
                center_fmt,
                small_fmt,
            })
        }
    }

    fn draw(&self, dpi: f32, hovered: bool) -> Result<(), String> {
        let cfg = config::current();
        let is_light = cfg.theme == Theme::Light;
        let ctx = &self.ctx;
        // SAFETY: Valid D2D/DXGI/DComp resources retained on `self`.
        unsafe {
            ctx.SetDpi(dpi, dpi);

            let border = ctx
                .CreateSolidColorBrush(
                    &if is_light {
                        rgba(0.0, 0.0, 0.0, 0.14)
                    } else {
                        rgba(1.0, 1.0, 1.0, 0.16)
                    },
                    None,
                )
                .map_err(|e| format!("border brush: {e}"))?;
            let pill = ctx
                .CreateSolidColorBrush(
                    &if is_light {
                        rgba(0.0, 0.0, 0.0, 0.08)
                    } else {
                        rgba(1.0, 1.0, 1.0, 0.14)
                    },
                    None,
                )
                .map_err(|e| format!("pill brush: {e}"))?;
            let white = ctx
                .CreateSolidColorBrush(
                    &if is_light {
                        rgba(0.08, 0.08, 0.12, 0.95)
                    } else {
                        rgba(1.0, 1.0, 1.0, 0.95)
                    },
                    None,
                )
                .map_err(|e| format!("white brush: {e}"))?;
            let muted = ctx
                .CreateSolidColorBrush(
                    &if is_light {
                        rgba(0.08, 0.08, 0.12, 0.66)
                    } else {
                        rgba(1.0, 1.0, 1.0, 0.68)
                    },
                    None,
                )
                .map_err(|e| format!("muted brush: {e}"))?;
            let faint = ctx
                .CreateSolidColorBrush(
                    &if is_light {
                        rgba(0.08, 0.08, 0.12, 0.48)
                    } else {
                        rgba(1.0, 1.0, 1.0, 0.48)
                    },
                    None,
                )
                .map_err(|e| format!("faint brush: {e}"))?;

            ctx.BeginDraw();
            ctx.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));

            draw_liquid_glass_panel(ctx, CARD_W_DIP, CARD_H_DIP, 11.5, cfg)?;
            draw_brand_mark(ctx, 26.0, 23.0, 28.0);

            // Header: `glassalt` + muted version pill.
            let title_u16: Vec<u16> = "glassalt".encode_utf16().collect();
            ctx.DrawText(
                &title_u16,
                &self.title_fmt,
                &rect(62.0, 22.0, 110.0, 32.0),
                &white,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );

            let ver_pill = D2D1_ROUNDED_RECT {
                rect: rect(154.0, 28.0, 52.0, 22.0),
                radiusX: 11.0,
                radiusY: 11.0,
            };
            ctx.FillRoundedRectangle(&ver_pill, &pill);
            let ver_u16: Vec<u16> = format!("v{}", env!("CARGO_PKG_VERSION"))
                .encode_utf16()
                .collect();
            ctx.DrawText(
                &ver_u16,
                &self.small_fmt,
                &ver_pill.rect,
                &muted,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );

            // Subtitle.
            let sub_u16: Vec<u16> = "Running quietly in your system tray."
                .encode_utf16()
                .collect();
            ctx.DrawText(
                &sub_u16,
                &self.sub_fmt,
                &rect(28.0, 56.0, CARD_W_DIP - 56.0, 24.0),
                &muted,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );

            // Clean 2-column keycap grid.
            let entries = [
                ("Alt + Tab", "Cycle apps"),
                ("Alt + ~", "Same-app windows"),
                ("↓", "Expand group"),
                ("W", "Close window"),
                ("Q", "Quit app group"),
                ("Esc", "Cancel"),
            ];
            for (idx, (key, desc)) in entries.iter().enumerate() {
                let col = (idx % 2) as f32;
                let row = (idx / 2) as f32;
                let x = 28.0 + col * 188.0;
                let y = 98.0 + row * 38.0;

                let cap = D2D1_ROUNDED_RECT {
                    rect: rect(x, y, 68.0, 26.0),
                    radiusX: 6.0,
                    radiusY: 6.0,
                };
                ctx.FillRoundedRectangle(&cap, &pill);
                ctx.DrawRoundedRectangle(&cap, &border, 1.0, None);
                let k_u16: Vec<u16> = key.encode_utf16().collect();
                ctx.DrawText(
                    &k_u16,
                    &self.small_fmt,
                    &cap.rect,
                    &white,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );

                let d_u16: Vec<u16> = desc.encode_utf16().collect();
                ctx.DrawText(
                    &d_u16,
                    &self.sub_fmt,
                    &rect(x + 78.0, y, 108.0, 26.0),
                    &muted,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }

            // Primary rounded `Got it` button with specular rim + hover highlight.
            let btn_rect = RectF {
                x: BTN_X_DIP,
                y: BTN_Y_DIP,
                w: BTN_W_DIP,
                h: BTN_H_DIP,
            };
            draw_specular_pill(ctx, btn_rect, 10.0, cfg)?;
            if hovered {
                let hover_fill = ctx
                    .CreateSolidColorBrush(&rgba(1.0, 1.0, 1.0, 0.12), None)
                    .map_err(|e| format!("hover brush: {e}"))?;
                let btn_rr = D2D1_ROUNDED_RECT {
                    rect: rect(BTN_X_DIP, BTN_Y_DIP, BTN_W_DIP, BTN_H_DIP),
                    radiusX: 10.0,
                    radiusY: 10.0,
                };
                ctx.FillRoundedRectangle(&btn_rr, &hover_fill);
            }
            let btn_u16: Vec<u16> = "Got it".encode_utf16().collect();
            ctx.DrawText(
                &btn_u16,
                &self.center_fmt,
                &rect(BTN_X_DIP, BTN_Y_DIP, BTN_W_DIP, BTN_H_DIP),
                &white,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );

            // Muted footer.
            let footer_u16: Vec<u16> = "Right-click the tray icon to pause or quit"
                .encode_utf16()
                .collect();
            ctx.DrawText(
                &footer_u16,
                &self.small_fmt,
                &rect(20.0, 272.0, CARD_W_DIP - 40.0, 20.0),
                &faint,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );

            ctx.EndDraw(None, None)
                .map_err(|e| format!("welcome EndDraw: {e}"))?;
            self.swap_chain
                .Present(1, DXGI_PRESENT(0))
                .ok()
                .map_err(|e| format!("welcome Present: {e}"))?;
            self.dcomp_device
                .Commit()
                .map_err(|e| format!("welcome DComp Commit: {e}"))?;
        }
        Ok(())
    }
}

fn run_welcome_card() -> Result<(), String> {
    let class_name = w!("glassalt_welcome_class");

    // SAFETY: Creating a compact frameless dark-Acrylic welcome card with retained DComp resources.
    unsafe {
        let hinstance = GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))?;
        WELCOME_CLASS_REGISTERED.get_or_init(|| {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(welcome_wnd_proc),
                hInstance: hinstance.into(),
                hbrBackground: HBRUSH(std::ptr::null_mut()),
                lpszClassName: class_name,
                ..Default::default()
            };
            RegisterClassW(&wc);
        });

        let mut pt = POINT::default();
        let _ = GetCursorPos(&raw mut pt);
        let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let work = if GetMonitorInfoW(monitor, &raw mut mi).as_bool() {
            mi.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            }
        };

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
            class_name,
            w!("glassalt"),
            WS_POPUP,
            work.left,
            work.top,
            CARD_W_DIP as i32,
            CARD_H_DIP as i32,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
        .map_err(|e| format!("CreateWindowExW(welcome) failed: {e}"))?;

        let dpi = GetDpiForWindow(hwnd).max(96);
        let scale = (dpi as f32) / 96.0;
        WELCOME_DPI_SCALE.store((scale * 100.0).round() as u32, Ordering::Release);

        let w_px = (CARD_W_DIP * scale).round() as i32;
        let h_px = (CARD_H_DIP * scale).round() as i32;
        let x = work.left + ((work.right - work.left) - w_px) / 2;
        let y = work.top + ((work.bottom - work.top) - h_px) / 2;

        apply_acrylic_backdrop(hwnd);
        let resources = WelcomeResources::create(hwnd, w_px as u32, h_px as u32)?;

        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w_px, h_px, SWP_SHOWWINDOW);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);

        // Draw and commit immediately after ShowWindow while `resources` stays alive.
        if let Err(err) = resources.draw(dpi as f32, false) {
            eprintln!("glassalt welcome draw error: {err}");
        }

        let mut last_hover = false;
        let mut msg = MSG::default();
        while !WELCOME_DISMISSED.load(Ordering::Acquire) {
            while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let cur_hover = WELCOME_BTN_HOVER.load(Ordering::Acquire);
            let needs_paint = WELCOME_NEEDS_PAINT.swap(false, Ordering::AcqRel);
            if needs_paint || cur_hover != last_hover {
                last_hover = cur_hover;
                if let Err(err) = resources.draw(dpi as f32, cur_hover) {
                    eprintln!("glassalt welcome redraw error: {err}");
                }
            }

            std::thread::sleep(std::time::Duration::from_millis(8));
        }

        drop(resources);
        let _ = DestroyWindow(hwnd);
    }

    Ok(())
}

const fn rgba(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

const fn rect(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

fn hit_test_button(lparam: LPARAM) -> bool {
    let scale = (WELCOME_DPI_SCALE.load(Ordering::Acquire) as f32) / 100.0;
    let x_px = (lparam.0 & 0xFFFF) as i16 as f32;
    let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    let x_dip = x_px / scale.max(1.0);
    let y_dip = y_px / scale.max(1.0);
    (BTN_X_DIP..=BTN_X_DIP + BTN_W_DIP).contains(&x_dip)
        && (BTN_Y_DIP..=BTN_Y_DIP + BTN_H_DIP).contains(&y_dip)
}

unsafe extern "system" fn welcome_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            WELCOME_NEEDS_PAINT.store(true, Ordering::Release);
            // SAFETY: Validating the client rect so Windows stops re-sending WM_PAINT.
            unsafe {
                let _ = ValidateRect(Some(hwnd), None);
            }
            return LRESULT(0);
        }
        WM_MOUSEMOVE => {
            WELCOME_BTN_HOVER.store(hit_test_button(lparam), Ordering::Release);
            return LRESULT(0);
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_ESCAPE.0 || vk == VK_RETURN.0 {
                WELCOME_DISMISSED.store(true, Ordering::Release);
                return LRESULT(0);
            }
        }
        WM_CLOSE => {
            WELCOME_DISMISSED.store(true, Ordering::Release);
            return LRESULT(0);
        }
        WM_LBUTTONDOWN if hit_test_button(lparam) => {
            WELCOME_DISMISSED.store(true, Ordering::Release);
            return LRESULT(0);
        }
        _ => {}
    }
    // SAFETY: Default window procedure for unhandled messages.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_TRAY_ICON {
        let event = (lparam.0 as u32) & 0xFFFF;
        if event == WM_RBUTTONUP {
            // SAFETY: Displaying the synchronous tray popup menu on the owner HWND's thread.
            unsafe {
                show_context_menu(hwnd);
            }
            return LRESULT(0);
        } else if event == WM_LBUTTONDBLCLK {
            WELCOME_REQUESTED.store(true, Ordering::Release);
            return LRESULT(0);
        }
    }
    // SAFETY: Default window procedure for unhandled messages.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe fn show_context_menu(hwnd: HWND) {
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };

    let header = HSTRING::from(format!("glassalt v{}", env!("CARGO_PKG_VERSION")));
    let pause_label = if HookHandle::is_paused() {
        w!("Resume")
    } else {
        w!("Pause")
    };

    // SAFETY: Building and displaying a synchronous popup menu anchored at cursor.
    unsafe {
        let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, &header);
        let _ = AppendMenuW(menu, MF_STRING, CMD_TOGGLE_PAUSE as usize, pause_label);
        let _ = AppendMenuW(menu, MF_STRING, CMD_SETTINGS as usize, w!("Settings…"));
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            CMD_WELCOME as usize,
            w!("Open Startup Welcome / Controls"),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, CMD_EXIT as usize, w!("Exit glassalt"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&raw mut pt);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);

        match cmd.0 as u32 {
            CMD_TOGGLE_PAUSE => {
                HookHandle::set_paused(!HookHandle::is_paused());
            }
            CMD_SETTINGS => {
                SETTINGS_REQUESTED.store(true, Ordering::Release);
            }
            CMD_WELCOME => {
                WELCOME_REQUESTED.store(true, Ordering::Release);
            }
            CMD_EXIT => {
                EXIT_REQUESTED.store(true, Ordering::Release);
            }
            _ => {}
        }
    }
}
