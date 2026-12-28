//! Resident translucent glass overlay rendered with DirectComposition + Direct2D + DirectWrite.
//!
//! - Pre-warmed hidden top-level `HWND` (`WS_POPUP`, `WS_EX_TOPMOST | WS_EX_TOOLWINDOW |
//!   WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP`).
//! - Windows 11 Acrylic backdrop (`DWMSBT_TRANSIENTWINDOW`) + `DWMWCP_ROUND` corners
//!   + crisp 1-DIP inner stroke.
//! - Pure-Rust layout calculation (`compute_strip_layout`) with zero Win32 imports.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_EXTEND_MODE_CLAMP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_GAMMA_2_2, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_ROUNDED_RECT, D2D1CreateFactory, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext,
    ID2D1Factory1, ID2D1SolidColorBrush,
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
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dwm::{
    DWM_SYSTEMBACKDROP_TYPE, DWM_WINDOW_CORNER_PREFERENCE, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_PRESENT, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice, IDXGIFactory2, IDXGISurface, IDXGISwapChain1,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HBRUSH, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    MonitorFromWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos,
    GetForegroundWindow, HWND_TOPMOST, RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, SetWindowPos, ShowWindow, WM_DPICHANGED, WNDCLASSW, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{HSTRING, Interface, w};

use crate::config::{self, Config, Theme};
use crate::icons::IconBitmap;

const DEFAULT_DPI: u32 = 96;
const DWMSBT_TRANSIENTWINDOW: i32 = 3; // Acrylic transient backdrop (Windows 11 Build 22621+)
const MAX_DOTS: usize = 5;

const BASE_TILE_DIP: f32 = 88.0;
const BASE_ICON_DIP: f32 = 56.0;
const BASE_GAP_DIP: f32 = 12.0;
const PAD_X_DIP: f32 = 24.0;
const PAD_TOP_DIP: f32 = 20.0;
const PAD_BOTTOM_DIP: f32 = 12.0;
const DOT_ROW_DIP: f32 = 12.0;
const TITLE_AREA_DIP: f32 = 26.0;
const HINT_AREA_DIP: f32 = 18.0;
const MIN_TILE_DIP: f32 = 52.0;
const MAX_MONITOR_FRACTION: f32 = 0.86;
const BOTTOM_HINT: &str =
    "Tab cycle  ·  ~ windows  ·  ↓ expand  ·  W close  ·  Q quit  ·  Esc cancel";

static LAST_DPI: AtomicU32 = AtomicU32::new(DEFAULT_DPI);
static CLASS_REGISTERED: OnceLock<()> = OnceLock::new();

/// Pure-Rust rectangle in DIPs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Pure-Rust 2D point in DIPs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointF {
    pub x: f32,
    pub y: f32,
}

/// Geometry for a single icon tile inside the switcher strip.
#[derive(Debug, Clone, PartialEq)]
pub struct TileLayout {
    pub pill_rect: RectF,
    pub icon_rect: RectF,
    pub chip_label: Option<u8>,
    pub chip_rect: Option<RectF>,
    pub dot_centers: Vec<PointF>,
}

/// Input parameters for [`compute_strip_layout`].
#[derive(Debug, Clone, Copy)]
pub struct StripInput<'a> {
    pub item_count: usize,
    pub selected_index: usize,
    pub window_counts: &'a [usize],
    pub monitor_width_px: i32,
    pub dpi_scale: f32,
}

/// Computed DIP + pixel layout for the overlay strip.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq)]
pub struct StripLayout {
    pub width_dip: f32,
    pub height_dip: f32,
    pub width_px: i32,
    pub height_px: i32,
    pub tile_size_dip: f32,
    pub icon_size_dip: f32,
    pub title_y_dip: f32,
    pub title_h_dip: f32,
    pub tiles: Vec<TileLayout>,
    pub selected_pill: Option<RectF>,
    pub dpi_scale: f32,
}

/// Pure-Rust single-row strip layout helper (zero Win32 imports).
///
/// Scales tiles down smoothly when many windows are open so the strip stays within
/// `MAX_MONITOR_FRACTION` of the active monitor's width.
#[must_use]
pub fn compute_strip_layout(input: StripInput<'_>) -> StripLayout {
    let dpi_scale = if input.dpi_scale.is_finite() && input.dpi_scale > 0.0 {
        input.dpi_scale
    } else {
        1.0
    };

    if input.item_count == 0 {
        let w_dip = PAD_X_DIP * 2.0 + BASE_TILE_DIP;
        let h_dip = PAD_TOP_DIP
            + BASE_TILE_DIP
            + DOT_ROW_DIP
            + TITLE_AREA_DIP
            + HINT_AREA_DIP
            + PAD_BOTTOM_DIP;
        return StripLayout {
            width_dip: w_dip,
            height_dip: h_dip,
            width_px: (w_dip * dpi_scale).round().max(1.0) as i32,
            height_px: (h_dip * dpi_scale).round().max(1.0) as i32,
            tile_size_dip: BASE_TILE_DIP,
            icon_size_dip: BASE_ICON_DIP,
            title_y_dip: PAD_TOP_DIP + BASE_TILE_DIP + DOT_ROW_DIP,
            title_h_dip: TITLE_AREA_DIP,
            tiles: Vec::new(),
            selected_pill: None,
            dpi_scale,
        };
    }

    let n = input.item_count;
    let monitor_dip = (input.monitor_width_px.max(320) as f32) / dpi_scale;
    let max_strip_dip = (monitor_dip * MAX_MONITOR_FRACTION).max(MIN_TILE_DIP + PAD_X_DIP * 2.0);
    let gaps_total = BASE_GAP_DIP * (n.saturating_sub(1) as f32);
    let natural_width = PAD_X_DIP * 2.0 + gaps_total + BASE_TILE_DIP * (n as f32);

    let tile_size_dip = if natural_width > max_strip_dip {
        let available_for_tiles = (max_strip_dip - PAD_X_DIP * 2.0 - gaps_total).max(0.0);
        (available_for_tiles / (n as f32)).clamp(MIN_TILE_DIP, BASE_TILE_DIP)
    } else {
        BASE_TILE_DIP
    };

    let icon_size_dip = (tile_size_dip * (BASE_ICON_DIP / BASE_TILE_DIP)).max(28.0);
    let width_dip = (PAD_X_DIP * 2.0 + gaps_total + tile_size_dip * (n as f32)).min(max_strip_dip);
    let height_dip =
        PAD_TOP_DIP + tile_size_dip + DOT_ROW_DIP + TITLE_AREA_DIP + HINT_AREA_DIP + PAD_BOTTOM_DIP;

    let mut tiles = Vec::with_capacity(n);
    for i in 0..n {
        let pill_x = PAD_X_DIP + (i as f32) * (tile_size_dip + BASE_GAP_DIP);
        let pill_y = PAD_TOP_DIP;
        let pill_rect = RectF {
            x: pill_x,
            y: pill_y,
            w: tile_size_dip,
            h: tile_size_dip,
        };

        let icon_inset = (tile_size_dip - icon_size_dip) * 0.5;
        let icon_rect = RectF {
            x: pill_x + icon_inset,
            y: pill_y + icon_inset - 1.0,
            w: icon_size_dip,
            h: icon_size_dip,
        };

        let (chip_label, chip_rect) = if i < 9 {
            let chip_size = 16.0;
            (
                Some((i + 1) as u8),
                Some(RectF {
                    x: pill_x + tile_size_dip - chip_size - 4.0,
                    y: pill_y + 4.0,
                    w: chip_size,
                    h: chip_size,
                }),
            )
        } else {
            (None, None)
        };

        let win_count = input.window_counts.get(i).copied().unwrap_or(1);
        let mut dot_centers = Vec::new();
        if win_count > 1 {
            let dots = win_count.min(MAX_DOTS);
            let dot_spacing = 6.0;
            let row_w = dot_spacing * (dots.saturating_sub(1) as f32);
            let start_x = pill_x + tile_size_dip * 0.5 - row_w * 0.5;
            let dot_y = pill_y + tile_size_dip + 5.0;
            for d in 0..dots {
                dot_centers.push(PointF {
                    x: start_x + (d as f32) * dot_spacing,
                    y: dot_y,
                });
            }
        }

        tiles.push(TileLayout {
            pill_rect,
            icon_rect,
            chip_label,
            chip_rect,
            dot_centers,
        });
    }

    let selected_pill = tiles
        .get(input.selected_index)
        .or_else(|| tiles.first())
        .map(|t| t.pill_rect);

    StripLayout {
        width_dip,
        height_dip,
        width_px: (width_dip * dpi_scale).round().max(1.0) as i32,
        height_px: (height_dip * dpi_scale).round().max(1.0) as i32,
        tile_size_dip,
        icon_size_dip,
        title_y_dip: PAD_TOP_DIP + tile_size_dip + DOT_ROW_DIP,
        title_h_dip: TITLE_AREA_DIP,
        tiles,
        selected_pill,
        dpi_scale,
    }
}

/// Centers a pixel-sized overlay inside a monitor work area rectangle.
#[must_use]
pub const fn center_on_monitor(
    work_left: i32,
    work_top: i32,
    work_right: i32,
    work_bottom: i32,
    width_px: i32,
    height_px: i32,
) -> (i32, i32) {
    let work_w = work_right.saturating_sub(work_left);
    let work_h = work_bottom.saturating_sub(work_top);
    let x = work_left + (work_w - width_px) / 2;
    let y = work_top + (work_h - height_px) / 2;
    (x, y)
}

/// Item displayed in a single slot of the glass overlay strip.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct OverlayItem {
    pub title: String,
    pub window_count: usize,
    pub icon: Option<IconBitmap>,
}

/// RAII wrapper ensuring `DestroyWindow` runs on drop.
struct HwndGuard(HWND);

impl Drop for HwndGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is an owned top-level overlay window created by `GlassOverlay`.
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }
}

struct DeviceResources {
    _d3d_device: ID3D11Device,
    dcomp_device: IDCompositionDevice,
    _dcomp_target: IDCompositionTarget,
    _dcomp_root: IDCompositionVisual,
    swap_chain: IDXGISwapChain1,
    d2d_context: ID2D1DeviceContext,
    target_bitmap: Option<ID2D1Bitmap1>,
    title_format: IDWriteTextFormat,
    chip_format: IDWriteTextFormat,
    hint_format: IDWriteTextFormat,
    width_px: u32,
    height_px: u32,
}

/// Pre-warmed resident Windows 11 Acrylic switcher overlay.
#[allow(dead_code)]
pub struct GlassOverlay {
    hwnd: HwndGuard,
    gfx: DeviceResources,
}

impl GlassOverlay {
    /// Creates and pre-warms the hidden resident `HWND` and DirectComposition pipeline.
    #[allow(dead_code)]
    pub fn create() -> Result<Self, String> {
        let hwnd = create_resident_hwnd()?;
        apply_acrylic_backdrop(hwnd.0);

        let initial_dpi = query_window_dpi(hwnd.0);
        LAST_DPI.store(initial_dpi, Ordering::Release);

        let gfx = init_device_resources(hwnd.0, 256, 128)?;
        Ok(Self { hwnd, gfx })
    }

    /// Returns the underlying resident `HWND`.
    #[allow(dead_code)]
    #[must_use]
    pub fn hwnd(&self) -> HWND {
        self.hwnd.0
    }

    /// Renders `items` onto the resident DirectComposition surface, anchors centered
    /// on the active monitor, and reveals with `SW_SHOWNOACTIVATE`.
    #[allow(dead_code)]
    pub fn render_and_show(
        &mut self,
        items: &[OverlayItem],
        selected_index: usize,
    ) -> Result<(), String> {
        self.render_and_show_with_labels(items, selected_index, false)
    }

    /// Renders `items` with optional per-tile window labels (used in `WindowCycle`).
    #[allow(dead_code)]
    pub fn render_and_show_with_labels(
        &mut self,
        items: &[OverlayItem],
        selected_index: usize,
        show_tile_labels: bool,
    ) -> Result<(), String> {
        let cfg = config::current();
        apply_acrylic_backdrop_themed(self.hwnd.0, cfg.theme, cfg.clearness);

        let (work_rect, monitor_w, monitor_dpi) = active_monitor_work_area();
        // Use the target monitor's DPI, not the hidden window's (stale) previous monitor.
        let dpi = monitor_dpi.unwrap_or_else(|| query_window_dpi(self.hwnd.0));
        let dpi_scale = (dpi as f32) / (DEFAULT_DPI as f32);

        let counts: Vec<usize> = items.iter().map(|i| i.window_count).collect();
        let layout = compute_strip_layout(StripInput {
            item_count: items.len(),
            selected_index,
            window_counts: &counts,
            monitor_width_px: monitor_w,
            dpi_scale,
        });

        let w_px = layout.width_px.max(1) as u32;
        let h_px = layout.height_px.max(1) as u32;
        // Sleep/resume or a GPU reset leaves the resident D3D/D2D/DComp device removed;
        // rebuild the pipeline once and retry instead of failing forever.
        if let Err(first) = self.gfx.ensure_size(w_px, h_px) {
            self.gfx = init_device_resources(self.hwnd.0, w_px, h_px)
                .map_err(|e| format!("{first}; device recreate failed: {e}"))?;
        }

        let (x, y) = center_on_monitor(
            work_rect.left,
            work_rect.top,
            work_rect.right,
            work_rect.bottom,
            layout.width_px,
            layout.height_px,
        );

        if let Err(first) =
            self.draw_frame(&layout, items, selected_index, dpi as f32, show_tile_labels)
        {
            self.gfx = init_device_resources(self.hwnd.0, w_px, h_px)
                .map_err(|e| format!("{first}; device recreate failed: {e}"))?;
            self.draw_frame(&layout, items, selected_index, dpi as f32, show_tile_labels)?;
        }

        // SAFETY: Repositioning without stealing focus or activating the overlay.
        unsafe {
            let _ = SetWindowPos(
                self.hwnd.0,
                Some(HWND_TOPMOST),
                x,
                y,
                layout.width_px,
                layout.height_px,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = ShowWindow(self.hwnd.0, SW_SHOWNOACTIVATE);
        }

        Ok(())
    }

    /// Hides the overlay immediately without destroying its `HWND` or swap chain.
    #[allow(dead_code)]
    pub fn hide(&mut self) {
        // SAFETY: Hiding our own resident window.
        unsafe {
            let _ = ShowWindow(self.hwnd.0, SW_HIDE);
        }
    }

    fn draw_frame(
        &mut self,
        layout: &StripLayout,
        items: &[OverlayItem],
        selected_index: usize,
        dpi: f32,
        show_tile_labels: bool,
    ) -> Result<(), String> {
        let cfg = config::current();
        let is_light = cfg.theme == Theme::Light;
        let ctx = &self.gfx.d2d_context;

        // SAFETY: Standard Direct2D BeginDraw/EndDraw + DXGI flip swap chain present + DComp commit.
        unsafe {
            ctx.SetDpi(dpi, dpi);
            ctx.BeginDraw();

            // Clear fully transparent so Windows 11 Acrylic blurs directly behind the glass.
            ctx.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));

            draw_liquid_glass_panel(ctx, layout.width_dip, layout.height_dip, 11.5, cfg)?;

            let placeholder_brush = ctx
                .CreateSolidColorBrush(
                    &if is_light {
                        rgba(0.0, 0.0, 0.0, 0.08)
                    } else {
                        rgba(1.0, 1.0, 1.0, 0.10)
                    },
                    None,
                )
                .map_err(|e| format!("placeholder brush failed: {e}"))?;
            let chip_fill = ctx
                .CreateSolidColorBrush(&rgba(0.0, 0.0, 0.0, 0.44), None)
                .map_err(|e| format!("chip fill brush failed: {e}"))?;
            let text_brush = ctx
                .CreateSolidColorBrush(
                    &if is_light {
                        rgba(0.08, 0.08, 0.12, 0.94)
                    } else {
                        rgba(1.0, 1.0, 1.0, 0.96)
                    },
                    None,
                )
                .map_err(|e| format!("text brush failed: {e}"))?;
            let subtext_brush = ctx
                .CreateSolidColorBrush(
                    &if is_light {
                        rgba(0.08, 0.08, 0.12, 0.72)
                    } else {
                        rgba(1.0, 1.0, 1.0, 0.78)
                    },
                    None,
                )
                .map_err(|e| format!("subtext brush failed: {e}"))?;
            let hint_brush = ctx
                .CreateSolidColorBrush(
                    &if is_light {
                        rgba(0.08, 0.08, 0.12, 0.50)
                    } else {
                        rgba(1.0, 1.0, 1.0, 0.46)
                    },
                    None,
                )
                .map_err(|e| format!("hint brush failed: {e}"))?;
            let dot_brush = ctx
                .CreateSolidColorBrush(
                    &if is_light {
                        rgba(0.10, 0.10, 0.16, 0.70)
                    } else {
                        rgba(1.0, 1.0, 1.0, 0.80)
                    },
                    None,
                )
                .map_err(|e| format!("dot brush failed: {e}"))?;

            // Lifted selection pill with matching directional specular rim.
            if let Some(pill) = layout.selected_pill {
                draw_specular_pill(ctx, pill, 12.0, cfg)?;
            }

            // Icon tiles, 1-9 chips, and window-count dots.
            for (i, tile) in layout.tiles.iter().enumerate() {
                let icon_dest = to_d2d_rect(tile.icon_rect);
                if let Some(item) = items.get(i) {
                    if let Some(ref bmp) = item.icon {
                        if let Some(d2d_bmp) = create_icon_bitmap(ctx, bmp) {
                            ctx.DrawBitmap(
                                &d2d_bmp,
                                Some(&icon_dest),
                                1.0,
                                windows::Win32::Graphics::Direct2D::D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                                None,
                                None,
                            );
                        } else {
                            draw_placeholder(ctx, tile.icon_rect, &placeholder_brush);
                        }
                    } else {
                        draw_placeholder(ctx, tile.icon_rect, &placeholder_brush);
                    }
                }

                if cfg.show_chips
                    && let (Some(digit), Some(chip_rect)) = (tile.chip_label, tile.chip_rect)
                {
                    let chip_rr = rounded_rect(chip_rect, 5.0);
                    ctx.FillRoundedRectangle(&chip_rr, &chip_fill);
                    let label = digit.to_string();
                    let label_u16: Vec<u16> = label.encode_utf16().collect();
                    ctx.DrawText(
                        &label_u16,
                        &self.gfx.chip_format,
                        &to_d2d_rect(chip_rect),
                        &text_brush,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                    );
                }

                for dot in &tile.dot_centers {
                    let ellipse = windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                        point: windows_numerics::Vector2 { x: dot.x, y: dot.y },
                        radiusX: 2.0,
                        radiusY: 2.0,
                    };
                    ctx.FillEllipse(&ellipse, &dot_brush);
                }

                if show_tile_labels
                    && let Some(item) = items.get(i)
                    && !item.title.is_empty()
                {
                    let short: String = item.title.chars().take(12).collect();
                    let short_u16: Vec<u16> = short.encode_utf16().collect();
                    let label_rect = D2D_RECT_F {
                        left: tile.pill_rect.x - 2.0,
                        top: tile.pill_rect.y + tile.pill_rect.h - 1.0,
                        right: tile.pill_rect.x + tile.pill_rect.w + 2.0,
                        bottom: tile.pill_rect.y + tile.pill_rect.h + 13.0,
                    };
                    ctx.DrawText(
                        &short_u16,
                        &self.gfx.chip_format,
                        &label_rect,
                        &subtext_brush,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                    );
                }
            }

            // Active item title along bottom strip.
            if let Some(active) = items.get(selected_index).or_else(|| items.first())
                && !active.title.is_empty()
            {
                let title_u16: Vec<u16> = active.title.encode_utf16().collect();
                let title_rect = D2D_RECT_F {
                    left: PAD_X_DIP,
                    top: layout.title_y_dip,
                    right: layout.width_dip - PAD_X_DIP,
                    bottom: layout.title_y_dip + layout.title_h_dip,
                };
                ctx.DrawText(
                    &title_u16,
                    &self.gfx.title_format,
                    &title_rect,
                    &text_brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                );
            }

            // Muted bottom hint bar (respects live setting).
            if cfg.show_hint {
                let hint_u16: Vec<u16> = BOTTOM_HINT.encode_utf16().collect();
                let hint_rect = D2D_RECT_F {
                    left: PAD_X_DIP,
                    top: layout.title_y_dip + layout.title_h_dip,
                    right: layout.width_dip - PAD_X_DIP,
                    bottom: layout.title_y_dip + layout.title_h_dip + HINT_AREA_DIP,
                };
                ctx.DrawText(
                    &hint_u16,
                    &self.gfx.hint_format,
                    &hint_rect,
                    &hint_brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                );
            }

            ctx.EndDraw(None, None)
                .map_err(|e| format!("Direct2D EndDraw failed: {e}"))?;

            // Present with zero wait for minimal popup latency.
            self.gfx
                .swap_chain
                .Present(0, DXGI_PRESENT(0))
                .ok()
                .map_err(|e| format!("swap chain Present failed: {e}"))?;

            self.gfx
                .dcomp_device
                .Commit()
                .map_err(|e| format!("DirectComposition Commit failed: {e}"))?;
        }

        Ok(())
    }
}

impl DeviceResources {
    fn ensure_size(&mut self, width_px: u32, height_px: u32) -> Result<(), String> {
        if self.width_px == width_px && self.height_px == height_px {
            return Ok(());
        }

        // Release target bitmap before resizing the DXGI swap chain.
        // SAFETY: Unbinding the target before `ResizeBuffers`.
        unsafe {
            self.d2d_context.SetTarget(None);
            self.target_bitmap = None;
            self.swap_chain
                .ResizeBuffers(
                    2,
                    width_px,
                    height_px,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    windows::Win32::Graphics::Dxgi::DXGI_SWAP_CHAIN_FLAG(0),
                )
                .map_err(|e| format!("ResizeBuffers failed: {e}"))?;
            let bmp = create_target_bitmap(&self.d2d_context, &self.swap_chain)?;
            self.d2d_context.SetTarget(&bmp);
            self.target_bitmap = Some(bmp);
        }

        self.width_px = width_px;
        self.height_px = height_px;
        Ok(())
    }
}

fn create_resident_hwnd() -> Result<HwndGuard, String> {
    let class_name = w!("glassalt_overlay_class");
    // SAFETY: Registering the overlay window class once per process.
    unsafe {
        let hinstance = GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))?;
        CLASS_REGISTERED.get_or_init(|| {
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(overlay_wnd_proc),
                hInstance: hinstance.into(),
                hbrBackground: HBRUSH(std::ptr::null_mut()),
                lpszClassName: class_name,
                ..Default::default()
            };
            RegisterClassW(&wc);
        });

        let ex_style =
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP;
        let hwnd = CreateWindowExW(
            ex_style,
            class_name,
            w!("glassalt"),
            WS_POPUP,
            0,
            0,
            256,
            128,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
        .map_err(|e| format!("CreateWindowExW failed: {e}"))?;

        Ok(HwndGuard(hwnd))
    }
}

/// Draws the multi-layer "Liquid Glass" surface sheen + directional specular rim
/// shared by the switcher overlay, Welcome Card, and Settings Card.
///
/// # Safety
/// Must be called inside an active Direct2D `BeginDraw` / `EndDraw` bracket on `ctx`.
pub unsafe fn draw_liquid_glass_panel(
    ctx: &ID2D1DeviceContext,
    width_dip: f32,
    height_dip: f32,
    radius: f32,
    cfg: Config,
) -> Result<(), String> {
    let is_light = cfg.theme == Theme::Light;
    let outer = D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F {
            left: 0.5,
            top: 0.5,
            right: width_dip - 0.5,
            bottom: height_dip - 0.5,
        },
        radiusX: radius,
        radiusY: radius,
    };

    unsafe {
        // Subtle top-edge inner sheen fading out over the top ~28% of the glass panel.
        let sheen_top_alpha = if is_light { 0.24 } else { 0.10 };
        let sheen_stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: rgba(1.0, 1.0, 1.0, sheen_top_alpha),
            },
            D2D1_GRADIENT_STOP {
                position: 0.28,
                color: rgba(1.0, 1.0, 1.0, 0.0),
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: rgba(1.0, 1.0, 1.0, 0.0),
            },
        ];
        if let Ok(stop_col) =
            windows::Win32::Graphics::Direct2D::ID2D1RenderTarget::CreateGradientStopCollection(
                ctx,
                &sheen_stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            )
        {
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: windows_numerics::Vector2 { x: 0.0, y: 0.0 },
                endPoint: windows_numerics::Vector2 {
                    x: 0.0,
                    y: height_dip,
                },
            };
            if let Ok(sheen_brush) = ctx.CreateLinearGradientBrush(&props, None, &stop_col) {
                ctx.FillRoundedRectangle(&outer, &sheen_brush);
            }
        }

        // Directional specular rim stroke (top-left bright -> soft sides -> bottom-right bounce).
        if cfg.specular_glow {
            let rim_stops = [
                D2D1_GRADIENT_STOP {
                    position: 0.0,
                    color: rgba(1.0, 1.0, 1.0, if is_light { 0.72 } else { 0.52 }),
                },
                D2D1_GRADIENT_STOP {
                    position: 0.45,
                    color: rgba(1.0, 1.0, 1.0, if is_light { 0.20 } else { 0.12 }),
                },
                D2D1_GRADIENT_STOP {
                    position: 1.0,
                    color: rgba(0.86, 0.84, 1.0, if is_light { 0.46 } else { 0.32 }),
                },
            ];
            let stop_col =
                windows::Win32::Graphics::Direct2D::ID2D1RenderTarget::CreateGradientStopCollection(
                    ctx,
                    &rim_stops,
                    D2D1_GAMMA_2_2,
                    D2D1_EXTEND_MODE_CLAMP,
                )
                .map_err(|e| format!("rim stops failed: {e}"))?;
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: windows_numerics::Vector2 { x: 0.0, y: 0.0 },
                endPoint: windows_numerics::Vector2 {
                    x: width_dip,
                    y: height_dip,
                },
            };
            let rim_brush = ctx
                .CreateLinearGradientBrush(&props, None, &stop_col)
                .map_err(|e| format!("rim brush failed: {e}"))?;
            ctx.DrawRoundedRectangle(&outer, &rim_brush, 1.0, None);
        } else {
            let flat = ctx
                .CreateSolidColorBrush(
                    &rgba(1.0, 1.0, 1.0, if is_light { 0.32 } else { 0.14 }),
                    None,
                )
                .map_err(|e| format!("flat rim brush failed: {e}"))?;
            ctx.DrawRoundedRectangle(&outer, &flat, 1.0, None);
        }
    }

    Ok(())
}

/// Draws a lifted pill with a directional specular rim (used for selection & toggles).
///
/// # Safety
/// Must be called inside an active Direct2D `BeginDraw` / `EndDraw` bracket on `ctx`.
pub unsafe fn draw_specular_pill(
    ctx: &ID2D1DeviceContext,
    rect: RectF,
    radius: f32,
    cfg: Config,
) -> Result<(), String> {
    let is_light = cfg.theme == Theme::Light;
    let rr = rounded_rect(rect, radius);
    unsafe {
        let fill = ctx
            .CreateSolidColorBrush(
                &if is_light {
                    rgba(1.0, 1.0, 1.0, 0.38)
                } else {
                    rgba(1.0, 1.0, 1.0, 0.14)
                },
                None,
            )
            .map_err(|e| format!("pill fill failed: {e}"))?;
        ctx.FillRoundedRectangle(&rr, &fill);

        if cfg.specular_glow {
            let stops = [
                D2D1_GRADIENT_STOP {
                    position: 0.0,
                    color: rgba(1.0, 1.0, 1.0, if is_light { 0.78 } else { 0.48 }),
                },
                D2D1_GRADIENT_STOP {
                    position: 0.5,
                    color: rgba(1.0, 1.0, 1.0, if is_light { 0.22 } else { 0.12 }),
                },
                D2D1_GRADIENT_STOP {
                    position: 1.0,
                    color: rgba(0.86, 0.84, 1.0, if is_light { 0.44 } else { 0.28 }),
                },
            ];
            if let Ok(stop_col) =
                windows::Win32::Graphics::Direct2D::ID2D1RenderTarget::CreateGradientStopCollection(
                    ctx,
                    &stops,
                    D2D1_GAMMA_2_2,
                    D2D1_EXTEND_MODE_CLAMP,
                )
            {
                let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: windows_numerics::Vector2 {
                        x: rect.x,
                        y: rect.y,
                    },
                    endPoint: windows_numerics::Vector2 {
                        x: rect.x + rect.w,
                        y: rect.y + rect.h,
                    },
                };
                if let Ok(stroke) = ctx.CreateLinearGradientBrush(&props, None, &stop_col) {
                    ctx.DrawRoundedRectangle(&rr, &stroke, 1.0, None);
                }
            }
        } else {
            let stroke = ctx
                .CreateSolidColorBrush(&rgba(1.0, 1.0, 1.0, 0.18), None)
                .map_err(|e| format!("pill stroke failed: {e}"))?;
            ctx.DrawRoundedRectangle(&rr, &stroke, 1.0, None);
        }
    }
    Ok(())
}

/// Draws the crisp overlapping frosted glass panes brand mark inside dialog headers.
///
/// # Safety
/// Must be called inside an active Direct2D `BeginDraw` / `EndDraw` bracket on `ctx`.
pub unsafe fn draw_brand_mark(ctx: &ID2D1DeviceContext, x: f32, y: f32, size: f32) {
    let s = size / 32.0;
    unsafe {
        let back_fill = ctx.CreateSolidColorBrush(&rgba(0.72, 0.67, 1.0, 0.30), None);
        let back_stroke = ctx.CreateSolidColorBrush(&rgba(0.85, 0.82, 1.0, 0.38), None);
        let front_fill = ctx.CreateSolidColorBrush(&rgba(1.0, 1.0, 1.0, 0.42), None);
        let front_stroke = ctx.CreateSolidColorBrush(&rgba(1.0, 1.0, 1.0, 0.72), None);

        let back = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: x + 2.0 * s,
                top: y + 4.0 * s,
                right: x + 21.0 * s,
                bottom: y + 19.0 * s,
            },
            radiusX: 4.5 * s,
            radiusY: 4.5 * s,
        };
        let front = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: x + 11.0 * s,
                top: y + 13.0 * s,
                right: x + 30.0 * s,
                bottom: y + 28.0 * s,
            },
            radiusX: 4.5 * s,
            radiusY: 4.5 * s,
        };

        if let Ok(b) = back_fill {
            ctx.FillRoundedRectangle(&back, &b);
        }
        if let Ok(b) = back_stroke {
            ctx.DrawRoundedRectangle(&back, &b, 1.0, None);
        }
        if let Ok(f) = front_fill {
            ctx.FillRoundedRectangle(&front, &f);
        }
        if let Ok(f) = front_stroke {
            ctx.DrawRoundedRectangle(&front, &f, 1.0, None);
        }
    }
}

/// Applies real Acrylic blur to `hwnd` using the active theme & clearness settings.
pub fn apply_acrylic_backdrop(hwnd: HWND) {
    let cfg = config::current();
    apply_acrylic_backdrop_themed(hwnd, cfg.theme, cfg.clearness);
}

/// Applies real Acrylic blur to `hwnd` with an explicit theme and clearness level.
pub fn apply_acrylic_backdrop_themed(hwnd: HWND, theme: Theme, clearness: config::Clearness) {
    #[repr(C)]
    struct AccentPolicy {
        accent_state: u32,
        accent_flags: u32,
        gradient_color: u32,
        animation_id: u32,
    }

    #[repr(C)]
    struct WindowCompositionAttribData {
        attrib: u32,
        pv_data: *mut std::ffi::c_void,
        cb_data: usize,
    }

    type SetWindowCompositionAttributeFn =
        unsafe extern "system" fn(HWND, *mut WindowCompositionAttribData) -> i32;

    const WCA_ACCENT_POLICY: u32 = 19;
    const ACCENT_ENABLE_ACRYLICBLURBEHIND: u32 = 4;
    let tint_abgr = clearness.accent_abgr(theme);

    // SAFETY: Standard DWM + Win11 composition attribute calls.
    unsafe {
        let dark = windows::core::BOOL(i32::from(theme == Theme::Dark));
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const dark).cast(),
            size_of::<windows::core::BOOL>() as u32,
        );

        let corner: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const corner).cast(),
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );

        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

        let mut applied_accent = false;
        if let Ok(user32) = GetModuleHandleW(w!("user32.dll"))
            && let Some(proc) = windows::Win32::System::LibraryLoader::GetProcAddress(
                user32,
                windows::core::s!("SetWindowCompositionAttribute"),
            )
        {
            let set_wca: SetWindowCompositionAttributeFn = std::mem::transmute(proc);
            let mut accent = AccentPolicy {
                accent_state: ACCENT_ENABLE_ACRYLICBLURBEHIND,
                accent_flags: 2,
                gradient_color: tint_abgr,
                animation_id: 0,
            };
            let mut data = WindowCompositionAttribData {
                attrib: WCA_ACCENT_POLICY,
                pv_data: (&raw mut accent).cast(),
                cb_data: size_of::<AccentPolicy>(),
            };
            applied_accent = set_wca(hwnd, &raw mut data) != 0;
        }

        if !applied_accent {
            let backdrop = DWM_SYSTEMBACKDROP_TYPE(DWMSBT_TRANSIENTWINDOW);
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                (&raw const backdrop).cast(),
                size_of::<DWM_SYSTEMBACKDROP_TYPE>() as u32,
            );
        }
    }
}

fn init_device_resources(
    hwnd: HWND,
    width_px: u32,
    height_px: u32,
) -> Result<DeviceResources, String> {
    // SAFETY: Creating D3D11 + DXGI + DirectComposition + Direct2D + DirectWrite resources.
    unsafe {
        let mut d3d_device: Option<ID3D11Device> = None;
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
        let hr = D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            windows::Win32::Foundation::HMODULE::default(),
            flags,
            None,
            D3D11_SDK_VERSION,
            Some(&raw mut d3d_device),
            None,
            None,
        );
        if hr.is_err() {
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
            .map_err(|e| format!("D3D11CreateDevice (WARP) failed: {e}"))?;
        }
        let d3d_device = d3d_device.ok_or_else(|| "D3D11CreateDevice returned null".to_owned())?;
        let dxgi_device: IDXGIDevice = d3d_device
            .cast()
            .map_err(|e| format!("cast IDXGIDevice failed: {e}"))?;

        let d2d_factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
            .map_err(|e| format!("D2D1CreateFactory failed: {e}"))?;
        let d2d_device: ID2D1Device = d2d_factory
            .CreateDevice(&dxgi_device)
            .map_err(|e| format!("CreateDevice (D2D) failed: {e}"))?;
        let d2d_context = d2d_device
            .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
            .map_err(|e| format!("CreateDeviceContext failed: {e}"))?;

        let dxgi_adapter = dxgi_device
            .GetAdapter()
            .map_err(|e| format!("GetAdapter failed: {e}"))?;
        let dxgi_factory: IDXGIFactory2 = dxgi_adapter
            .GetParent()
            .map_err(|e| format!("GetParent(IDXGIFactory2) failed: {e}"))?;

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
        let swap_chain = dxgi_factory
            .CreateSwapChainForComposition(&dxgi_device, &desc, None)
            .map_err(|e| format!("CreateSwapChainForComposition failed: {e}"))?;

        let dcomp_device: IDCompositionDevice = DCompositionCreateDevice(&dxgi_device)
            .map_err(|e| format!("DCompositionCreateDevice failed: {e}"))?;
        let dcomp_target = dcomp_device
            .CreateTargetForHwnd(hwnd, true)
            .map_err(|e| format!("CreateTargetForHwnd failed: {e}"))?;
        let dcomp_root = dcomp_device
            .CreateVisual()
            .map_err(|e| format!("CreateVisual failed: {e}"))?;
        dcomp_root
            .SetContent(&swap_chain)
            .map_err(|e| format!("SetContent failed: {e}"))?;
        dcomp_target
            .SetRoot(&dcomp_root)
            .map_err(|e| format!("SetRoot failed: {e}"))?;
        dcomp_device
            .Commit()
            .map_err(|e| format!("initial DComp Commit failed: {e}"))?;

        let target_bitmap = create_target_bitmap(&d2d_context, &swap_chain)?;
        d2d_context.SetTarget(&target_bitmap);

        let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
            .map_err(|e| format!("DWriteCreateFactory failed: {e}"))?;
        let font_display = HSTRING::from("Segoe UI Variable Display");
        let font_text = HSTRING::from("Segoe UI Variable Text");
        let locale = HSTRING::from("en-us");

        let title_format = dwrite
            .CreateTextFormat(
                &font_display,
                None,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                14.0,
                &locale,
            )
            .map_err(|e| format!("CreateTextFormat(title) failed: {e}"))?;
        let _ = title_format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
        let _ = title_format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
        if let Ok(ellipsis) = dwrite.CreateEllipsisTrimmingSign(&title_format) {
            let trimming = DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                delimiter: 0,
                delimiterCount: 0,
            };
            let _ = title_format.SetTrimming(&trimming, Some(&ellipsis));
        }

        let chip_format = dwrite
            .CreateTextFormat(
                &font_text,
                None,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                10.0,
                &locale,
            )
            .map_err(|e| format!("CreateTextFormat(chip) failed: {e}"))?;
        let _ = chip_format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
        let _ = chip_format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);

        let hint_format = dwrite
            .CreateTextFormat(
                &font_text,
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                10.5,
                &locale,
            )
            .map_err(|e| format!("CreateTextFormat(hint) failed: {e}"))?;
        let _ = hint_format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
        let _ = hint_format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);

        Ok(DeviceResources {
            _d3d_device: d3d_device,
            dcomp_device,
            _dcomp_target: dcomp_target,
            _dcomp_root: dcomp_root,
            swap_chain,
            d2d_context,
            target_bitmap: Some(target_bitmap),
            title_format,
            chip_format,
            hint_format,
            width_px,
            height_px,
        })
    }
}

fn create_target_bitmap(
    ctx: &ID2D1DeviceContext,
    swap_chain: &IDXGISwapChain1,
) -> Result<ID2D1Bitmap1, String> {
    // SAFETY: Binding swap chain back buffer 0 as a Direct2D render target.
    unsafe {
        let surface: IDXGISurface = swap_chain
            .GetBuffer(0)
            .map_err(|e| format!("swap_chain.GetBuffer(0) failed: {e}"))?;
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: DEFAULT_DPI as f32,
            dpiY: DEFAULT_DPI as f32,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            ..Default::default()
        };
        ctx.CreateBitmapFromDxgiSurface(&surface, Some(&props))
            .map_err(|e| format!("CreateBitmapFromDxgiSurface failed: {e}"))
    }
}

fn create_icon_bitmap(ctx: &ID2D1DeviceContext, bmp: &IconBitmap) -> Option<ID2D1Bitmap1> {
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: DEFAULT_DPI as f32,
        dpiY: DEFAULT_DPI as f32,
        ..Default::default()
    };
    let size = windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U {
        width: bmp.width,
        height: bmp.height,
    };
    let pitch = bmp.width.checked_mul(4)?;
    // SAFETY: `bmp.pixels` holds `width * height * 4` premultiplied BGRA bytes.
    unsafe {
        ctx.CreateBitmap(size, Some(bmp.pixels.as_ptr().cast()), pitch, &props)
            .ok()
    }
}

fn draw_placeholder(ctx: &ID2D1DeviceContext, rect: RectF, brush: &ID2D1SolidColorBrush) {
    // SAFETY: Drawing a subtle rounded rectangle while async icon decoding completes.
    unsafe {
        ctx.FillRoundedRectangle(&rounded_rect(rect, 10.0), brush);
    }
}

fn active_monitor_work_area() -> (RECT, i32, Option<u32>) {
    // SAFETY: Anchor on cursor monitor, falling back to foreground window monitor.
    unsafe {
        let mut pt = POINT::default();
        let monitor = if GetCursorPos(&raw mut pt).is_ok() {
            MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST)
        } else {
            let fg = GetForegroundWindow();
            MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST)
        };

        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &raw mut mi).as_bool() {
            let w = (mi.rcWork.right - mi.rcWork.left).max(320);
            let (mut dx, mut dy) = (0u32, 0u32);
            let dpi = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &raw mut dx, &raw mut dy)
                .ok()
                .filter(|()| dx > 0)
                .map(|()| dx);
            (mi.rcWork, w, dpi)
        } else {
            let fallback = RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            };
            (fallback, 1920, None)
        }
    }
}

fn query_window_dpi(hwnd: HWND) -> u32 {
    // SAFETY: Querying per-monitor DPI for `hwnd`.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 {
        LAST_DPI.load(Ordering::Acquire).max(DEFAULT_DPI)
    } else {
        dpi
    }
}

const fn rgba(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

const fn to_d2d_rect(r: RectF) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.x,
        top: r.y,
        right: r.x + r.w,
        bottom: r.y + r.h,
    }
}

const fn rounded_rect(r: RectF, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect: to_d2d_rect(r),
        radiusX: radius,
        radiusY: radius,
    }
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_DPICHANGED {
        let new_dpi = (wparam.0 as u32) & 0xFFFF;
        if new_dpi > 0 {
            LAST_DPI.store(new_dpi, Ordering::Release);
        }
        return LRESULT(0);
    }
    // SAFETY: Default window procedure for unhandled messages.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_row_sizing_and_dots_for_grouped_apps() {
        let counts = [1, 3, 7];
        let layout = compute_strip_layout(StripInput {
            item_count: 3,
            selected_index: 1,
            window_counts: &counts,
            monitor_width_px: 1920,
            dpi_scale: 1.0,
        });

        assert_eq!(layout.tiles.len(), 3);
        assert_eq!(layout.tile_size_dip, BASE_TILE_DIP);
        assert!(layout.tiles[0].dot_centers.is_empty());
        assert_eq!(layout.tiles[1].dot_centers.len(), 3);
        // Capped at MAX_DOTS (5) even if 7 windows are open.
        assert_eq!(layout.tiles[2].dot_centers.len(), MAX_DOTS);
        assert_eq!(layout.selected_pill, Some(layout.tiles[1].pill_rect));
    }

    #[test]
    fn max_width_clamps_smoothly_for_many_windows() {
        let counts = vec![1; 20];
        let layout = compute_strip_layout(StripInput {
            item_count: 20,
            selected_index: 0,
            window_counts: &counts,
            monitor_width_px: 1280,
            dpi_scale: 1.0,
        });

        assert!(layout.width_dip <= 1280.0 * MAX_MONITOR_FRACTION + 0.01);
        assert!(layout.tile_size_dip >= MIN_TILE_DIP);
        assert!(layout.tile_size_dip < BASE_TILE_DIP);
    }

    #[test]
    fn dpi_scaling_converts_dips_to_pixels() {
        let counts = [1, 1, 1, 1];
        let at_100 = compute_strip_layout(StripInput {
            item_count: 4,
            selected_index: 0,
            window_counts: &counts,
            monitor_width_px: 1920,
            dpi_scale: 1.0,
        });
        let at_150 = compute_strip_layout(StripInput {
            item_count: 4,
            selected_index: 0,
            window_counts: &counts,
            monitor_width_px: 2880,
            dpi_scale: 1.5,
        });

        assert_eq!(at_150.width_dip, at_100.width_dip);
        assert!((at_150.width_px as f32 - at_100.width_px as f32 * 1.5).abs() <= 1.0);
        assert!((at_150.height_px as f32 - at_100.height_px as f32 * 1.5).abs() <= 1.0);
    }

    #[test]
    fn chip_labels_only_index_one_through_nine() {
        let counts = vec![1; 12];
        let layout = compute_strip_layout(StripInput {
            item_count: 12,
            selected_index: 0,
            window_counts: &counts,
            monitor_width_px: 2560,
            dpi_scale: 1.0,
        });

        for i in 0..9 {
            assert_eq!(layout.tiles[i].chip_label, Some((i + 1) as u8));
            assert!(layout.tiles[i].chip_rect.is_some());
        }
        for i in 9..12 {
            assert_eq!(layout.tiles[i].chip_label, None);
            assert!(layout.tiles[i].chip_rect.is_none());
        }
    }

    #[test]
    fn center_on_monitor_handles_negative_coordinates() {
        let (x, y) = center_on_monitor(-1920, 0, 0, 1080, 400, 200);
        assert_eq!(x, -1160);
        assert_eq!(y, 440);
    }
}
