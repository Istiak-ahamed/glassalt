//! Frameless Liquid Glass Settings card.
//!
//! Reuses [`crate::overlay::apply_acrylic_backdrop_themed`],
//! [`crate::overlay::draw_liquid_glass_panel`], [`crate::overlay::draw_specular_pill`],
//! and [`crate::overlay::draw_brand_mark`] with retained DComp resources so it never renders blank.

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
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos, HWND_TOPMOST,
    MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SW_SHOW, SWP_SHOWWINDOW, SetForegroundWindow,
    SetWindowPos, ShowWindow, TranslateMessage, WM_CLOSE, WM_KEYDOWN, WM_LBUTTONDOWN, WM_PAINT,
    WNDCLASSW, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{HSTRING, Interface, w};

use crate::config::{self, Clearness, Config, Theme};
use crate::overlay::{
    RectF, apply_acrylic_backdrop_themed, draw_brand_mark, draw_liquid_glass_panel,
    draw_specular_pill,
};

const CARD_W_DIP: f32 = 440.0;
const CARD_H_DIP: f32 = 384.0;
const ROW_START_Y: f32 = 78.0;
const ROW_STEP_Y: f32 = 40.0;
const ROW_H: f32 = 30.0;
const CONTROL_X: f32 = 228.0;
const CONTROL_W: f32 = 184.0;
const DONE_X: f32 = 160.0;
const DONE_Y: f32 = 330.0;
const DONE_W: f32 = 120.0;
const DONE_H: f32 = 34.0;

static SETTINGS_CLASS_REGISTERED: OnceLock<()> = OnceLock::new();
static SETTINGS_OPEN: AtomicBool = AtomicBool::new(false);
static SETTINGS_DISMISSED: AtomicBool = AtomicBool::new(false);
static SETTINGS_NEEDS_PAINT: AtomicBool = AtomicBool::new(false);
static SETTINGS_DPI_SCALE: AtomicU32 = AtomicU32::new(100);
static PENDING_CLICK: AtomicU32 = AtomicU32::new(0);

/// Opens the live Liquid Glass Settings card.
pub fn show_settings_dialog() {
    if SETTINGS_OPEN.swap(true, Ordering::AcqRel) {
        return;
    }
    SETTINGS_DISMISSED.store(false, Ordering::Release);
    SETTINGS_NEEDS_PAINT.store(false, Ordering::Release);
    PENDING_CLICK.store(0, Ordering::Release);

    if let Err(err) = run_settings_card() {
        eprintln!("glassalt settings error: {err}");
    }
    SETTINGS_OPEN.store(false, Ordering::Release);
}

struct SettingsResources {
    _d3d_device: ID3D11Device,
    dcomp_device: IDCompositionDevice,
    _dcomp_target: IDCompositionTarget,
    _dcomp_root: IDCompositionVisual,
    swap_chain: IDXGISwapChain1,
    ctx: ID2D1DeviceContext,
    _target_bmp: ID2D1Bitmap1,
    title_fmt: IDWriteTextFormat,
    label_fmt: IDWriteTextFormat,
    center_fmt: IDWriteTextFormat,
    small_fmt: IDWriteTextFormat,
}

impl SettingsResources {
    fn create(hwnd: HWND, width_px: u32, height_px: u32) -> Result<Self, String> {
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
                .map_err(|e| format!("settings D3D11 failed: {e}"))?;
            }
            let d3d_device = d3d_device.ok_or_else(|| "settings D3D11 null".to_owned())?;
            let dxgi_device: IDXGIDevice = d3d_device.cast().map_err(|e| e.to_string())?;
            let d2d_factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                    .map_err(|e| e.to_string())?;
            let d2d_device: ID2D1Device = d2d_factory
                .CreateDevice(&dxgi_device)
                .map_err(|e| e.to_string())?;
            let ctx: ID2D1DeviceContext = d2d_device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                .map_err(|e| e.to_string())?;

            let dxgi_adapter = dxgi_device.GetAdapter().map_err(|e| e.to_string())?;
            let dxgi_factory: IDXGIFactory2 =
                dxgi_adapter.GetParent().map_err(|e| e.to_string())?;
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
                .map_err(|e| e.to_string())?;

            let dcomp_device: IDCompositionDevice =
                DCompositionCreateDevice(&dxgi_device).map_err(|e| e.to_string())?;
            let dcomp_target = dcomp_device
                .CreateTargetForHwnd(hwnd, true)
                .map_err(|e| e.to_string())?;
            let dcomp_root = dcomp_device.CreateVisual().map_err(|e| e.to_string())?;
            dcomp_root
                .SetContent(&swap_chain)
                .map_err(|e| e.to_string())?;
            dcomp_target
                .SetRoot(&dcomp_root)
                .map_err(|e| e.to_string())?;
            dcomp_device.Commit().map_err(|e| e.to_string())?;

            let surface: IDXGISurface = swap_chain.GetBuffer(0).map_err(|e| e.to_string())?;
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
                .map_err(|e| e.to_string())?;
            ctx.SetTarget(&target_bmp);

            let dwrite: IDWriteFactory =
                DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).map_err(|e| e.to_string())?;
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
                    20.0,
                    &locale,
                )
                .map_err(|e| e.to_string())?;
            let _ = title_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            let _ = title_fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);

            let label_fmt = dwrite
                .CreateTextFormat(
                    &text_font,
                    None,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    12.5,
                    &locale,
                )
                .map_err(|e| e.to_string())?;
            let _ = label_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            let _ = label_fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);

            let center_fmt = dwrite
                .CreateTextFormat(
                    &text_font,
                    None,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    11.5,
                    &locale,
                )
                .map_err(|e| e.to_string())?;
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
                .map_err(|e| e.to_string())?;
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
                label_fmt,
                center_fmt,
                small_fmt,
            })
        }
    }

    fn draw(&self, dpi: f32, cfg: Config) -> Result<(), String> {
        let is_light = cfg.theme == Theme::Light;
        let ctx = &self.ctx;

        unsafe {
            ctx.SetDpi(dpi, dpi);
            ctx.BeginDraw();
            ctx.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));

            draw_liquid_glass_panel(ctx, CARD_W_DIP, CARD_H_DIP, 11.5, cfg)?;
            draw_brand_mark(ctx, 26.0, 22.0, 28.0);

            let ink = ctx
                .CreateSolidColorBrush(
                    &if is_light {
                        rgba(0.08, 0.08, 0.12, 0.94)
                    } else {
                        rgba(1.0, 1.0, 1.0, 0.95)
                    },
                    None,
                )
                .map_err(|e| e.to_string())?;
            let muted = ctx
                .CreateSolidColorBrush(
                    &if is_light {
                        rgba(0.08, 0.08, 0.12, 0.65)
                    } else {
                        rgba(1.0, 1.0, 1.0, 0.68)
                    },
                    None,
                )
                .map_err(|e| e.to_string())?;
            let pill_bg = ctx
                .CreateSolidColorBrush(
                    &if is_light {
                        rgba(0.0, 0.0, 0.0, 0.07)
                    } else {
                        rgba(1.0, 1.0, 1.0, 0.08)
                    },
                    None,
                )
                .map_err(|e| e.to_string())?;

            let title: Vec<u16> = "Settings".encode_utf16().collect();
            ctx.DrawText(
                &title,
                &self.title_fmt,
                &rect(62.0, 20.0, 160.0, 32.0),
                &ink,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );

            let rows: [(&str, &[(&str, bool)]); 6] = [
                (
                    "Theme",
                    &[
                        ("Dark", cfg.theme == Theme::Dark),
                        ("Light", cfg.theme == Theme::Light),
                    ],
                ),
                (
                    "Glass Clearness",
                    &[
                        ("Clear", cfg.clearness == Clearness::Clear),
                        ("Balanced", cfg.clearness == Clearness::Balanced),
                        ("Frosted", cfg.clearness == Clearness::Frosted),
                    ],
                ),
                (
                    "Edge Specular Glow",
                    &[("On", cfg.specular_glow), ("Off", !cfg.specular_glow)],
                ),
                (
                    "Show Bottom Hint Bar",
                    &[("On", cfg.show_hint), ("Off", !cfg.show_hint)],
                ),
                (
                    "Show 1–9 Number Chips",
                    &[("On", cfg.show_chips), ("Off", !cfg.show_chips)],
                ),
                (
                    "Launch at Startup",
                    &[
                        ("On", cfg.launch_at_startup),
                        ("Off", !cfg.launch_at_startup),
                    ],
                ),
            ];

            for (row_idx, (label, options)) in rows.iter().enumerate() {
                let y = ROW_START_Y + (row_idx as f32) * ROW_STEP_Y;
                let lbl_u16: Vec<u16> = label.encode_utf16().collect();
                ctx.DrawText(
                    &lbl_u16,
                    &self.label_fmt,
                    &rect(28.0, y, 190.0, ROW_H),
                    &muted,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );

                let track = D2D1_ROUNDED_RECT {
                    rect: rect(CONTROL_X, y + 2.0, CONTROL_W, ROW_H - 4.0),
                    radiusX: 12.0,
                    radiusY: 12.0,
                };
                ctx.FillRoundedRectangle(&track, &pill_bg);

                let seg_w = CONTROL_W / (options.len() as f32);
                for (opt_idx, (opt_label, active)) in options.iter().enumerate() {
                    let sx = CONTROL_X + (opt_idx as f32) * seg_w + 2.0;
                    let sw = seg_w - 4.0;
                    let sr = RectF {
                        x: sx,
                        y: y + 4.0,
                        w: sw,
                        h: ROW_H - 8.0,
                    };
                    if *active {
                        draw_specular_pill(ctx, sr, 10.0, cfg)?;
                    }
                    let txt_u16: Vec<u16> = opt_label.encode_utf16().collect();
                    ctx.DrawText(
                        &txt_u16,
                        &self.small_fmt,
                        &rect(sr.x, sr.y, sr.w, sr.h),
                        if *active { &ink } else { &muted },
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        DWRITE_MEASURING_MODE_NATURAL,
                    );
                }
            }

            // Done button.
            draw_specular_pill(
                ctx,
                RectF {
                    x: DONE_X,
                    y: DONE_Y,
                    w: DONE_W,
                    h: DONE_H,
                },
                10.0,
                cfg,
            )?;
            let done_u16: Vec<u16> = "Done".encode_utf16().collect();
            ctx.DrawText(
                &done_u16,
                &self.center_fmt,
                &rect(DONE_X, DONE_Y, DONE_W, DONE_H),
                &ink,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );

            ctx.EndDraw(None, None).map_err(|e| e.to_string())?;
            self.swap_chain
                .Present(1, DXGI_PRESENT(0))
                .ok()
                .map_err(|e| e.to_string())?;
            self.dcomp_device.Commit().map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

fn run_settings_card() -> Result<(), String> {
    let class_name = w!("glassalt_settings_class");
    unsafe {
        let hinstance = GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))?;
        SETTINGS_CLASS_REGISTERED.get_or_init(|| {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(settings_wnd_proc),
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
            w!("glassalt settings"),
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
        .map_err(|e| format!("CreateWindowExW(settings): {e}"))?;

        let dpi = GetDpiForWindow(hwnd).max(96);
        let scale = (dpi as f32) / 96.0;
        SETTINGS_DPI_SCALE.store((scale * 100.0).round() as u32, Ordering::Release);

        let w_px = (CARD_W_DIP * scale).round() as i32;
        let h_px = (CARD_H_DIP * scale).round() as i32;
        let x = work.left + ((work.right - work.left) - w_px) / 2;
        let y = work.top + ((work.bottom - work.top) - h_px) / 2;

        let mut cfg = config::current();
        apply_acrylic_backdrop_themed(hwnd, cfg.theme, cfg.clearness);
        let resources = SettingsResources::create(hwnd, w_px as u32, h_px as u32)?;

        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w_px, h_px, SWP_SHOWWINDOW);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = resources.draw(dpi as f32, cfg);

        let mut msg = MSG::default();
        while !SETTINGS_DISMISSED.load(Ordering::Acquire) {
            while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let click = PENDING_CLICK.swap(0, Ordering::AcqRel);
            let mut redraw = SETTINGS_NEEDS_PAINT.swap(false, Ordering::AcqRel);

            if click != 0 {
                let x_dip = ((click >> 16) & 0xFFFF) as f32;
                let y_dip = (click & 0xFFFF) as f32;
                if apply_click(x_dip, y_dip, &mut cfg) {
                    apply_acrylic_backdrop_themed(hwnd, cfg.theme, cfg.clearness);
                    redraw = true;
                }
            }

            if redraw {
                let _ = resources.draw(dpi as f32, cfg);
            }

            std::thread::sleep(std::time::Duration::from_millis(8));
        }

        drop(resources);
        let _ = DestroyWindow(hwnd);
    }
    Ok(())
}

fn apply_click(x_dip: f32, y_dip: f32, cfg_out: &mut Config) -> bool {
    if (DONE_X..=DONE_X + DONE_W).contains(&x_dip) && (DONE_Y..=DONE_Y + DONE_H).contains(&y_dip) {
        SETTINGS_DISMISSED.store(true, Ordering::Release);
        return false;
    }

    if !(CONTROL_X..=CONTROL_X + CONTROL_W).contains(&x_dip) {
        return false;
    }

    for row in 0..6 {
        let y0 = ROW_START_Y + (row as f32) * ROW_STEP_Y;
        if (y0..=y0 + ROW_H).contains(&y_dip) {
            let rel = (x_dip - CONTROL_X) / CONTROL_W;
            let updated = config::update(|c| match row {
                0 => c.theme = if rel < 0.5 { Theme::Dark } else { Theme::Light },
                1 => {
                    c.clearness = if rel < 0.333 {
                        Clearness::Clear
                    } else if rel < 0.666 {
                        Clearness::Balanced
                    } else {
                        Clearness::Frosted
                    }
                }
                2 => c.specular_glow = rel < 0.5,
                3 => c.show_hint = rel < 0.5,
                4 => c.show_chips = rel < 0.5,
                5 => c.launch_at_startup = rel < 0.5,
                _ => {}
            });
            *cfg_out = updated;
            return true;
        }
    }
    false
}

unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            SETTINGS_NEEDS_PAINT.store(true, Ordering::Release);
            unsafe {
                let _ = ValidateRect(Some(hwnd), None);
            }
            return LRESULT(0);
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_ESCAPE.0 || vk == VK_RETURN.0 {
                SETTINGS_DISMISSED.store(true, Ordering::Release);
                return LRESULT(0);
            }
        }
        WM_CLOSE => {
            SETTINGS_DISMISSED.store(true, Ordering::Release);
            return LRESULT(0);
        }
        WM_LBUTTONDOWN => {
            let scale = (SETTINGS_DPI_SCALE.load(Ordering::Acquire) as f32) / 100.0;
            let x_dip = ((lparam.0 & 0xFFFF) as i16 as f32 / scale.max(1.0)).round() as u32;
            let y_dip = (((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale.max(1.0)).round() as u32;
            PENDING_CLICK.store((x_dip << 16) | (y_dip & 0xFFFF), Ordering::Release);
            return LRESULT(0);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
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
