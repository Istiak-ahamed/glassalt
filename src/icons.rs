//! 4-tier asynchronous high-DPI icon resolver with LRU cache.
//!
//! Extraction runs strictly on a dedicated background worker thread so the hook
//! and UI threads never stall on disk I/O, WIC decoding, or shell queries.
//!
//! Fallback chain:
//! 1. Packaged UWP / MSIX apps — `GetPackageFullName` -> `GetPackagePathByFullName`
//!    -> highest `targetsize-256` / `scale-400` / `scale-200` PNG in `AppxManifest.xml`
//!    -> WIC decode.
//! 2. Modern desktop & PWA windows — `IShellItemImageFactory::GetImage(256, 256, ...)`.
//! 3. Classic Win32 `.exe` — `SHGetFileInfoW(SHGFI_SYSICONINDEX)` -> `SHGetImageList(SHIL_JUMBO)`
//!    with alpha bounding-box inspection/crop for padded legacy glyphs.
//! 4. Window-class fallback — `SendMessageTimeoutW(WM_GETICON, ICON_BIG, 50 ms)` ->
//!    `GetClassLongPtrW(GCLP_HICON)`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GetDIBits, GetObjectW, HBITMAP, HGDIOBJ,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmapSource, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::Storage::Packaging::Appx::{GetPackageFullName, GetPackagePathByFullName};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Controls::{IImageList, ILD_TRANSPARENT};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SHFILEINFOW, SHGFI_SYSICONINDEX,
    SHGetFileInfoW, SHGetImageList, SHIL_EXTRALARGE, SHIL_JUMBO, SIIGBF_BIGGERSIZEOK,
    SIIGBF_ICONONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, GCLP_HICON, GetClassLongPtrW, GetIconInfo, HICON, ICON_BIG, ICONINFO,
    SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_GETICON,
};
use windows::core::{HSTRING, PCWSTR};

/// Cache key combining deterministic app identity and target pixel size.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IconCacheKey {
    pub group_key: String,
    pub target_px: u32,
}

/// Decoded 32-bit premultiplied BGRA bitmap ready for Direct2D upload.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconBitmap {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Non-transparent bounding box in pixel coordinates (`right` / `bottom` exclusive).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlphaBBox {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

impl AlphaBBox {
    #[must_use]
    pub const fn width(self) -> u32 {
        self.right.saturating_sub(self.left)
    }

    #[must_use]
    pub const fn height(self) -> u32 {
        self.bottom.saturating_sub(self.top)
    }
}

/// Minimal dependency-free LRU cache (`index 0` = least recently used).
#[derive(Debug, Clone)]
pub struct LruCache<K, V> {
    capacity: usize,
    items: Vec<(K, V)>,
}

impl<K: Eq, V> LruCache<K, V> {
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            items: Vec::with_capacity(capacity.min(128)),
        }
    }

    #[allow(dead_code)]
    #[must_use]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    #[allow(dead_code)]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Looks up `key`, promoting it to most-recently-used on hit.
    pub fn get(&mut self, key: &K) -> Option<&V> {
        let pos = self.items.iter().position(|(k, _)| k == key)?;
        let last = self.items.len() - 1;
        if pos != last {
            let entry = self.items.remove(pos);
            self.items.push(entry);
        }
        self.items.last().map(|(_, v)| v)
    }

    /// Inserts or updates `key`, evicting the least-recently-used entry if full.
    pub fn insert(&mut self, key: K, value: V) {
        if self.capacity == 0 {
            return;
        }
        if let Some(pos) = self.items.iter().position(|(k, _)| k == &key) {
            self.items.remove(pos);
        } else if self.items.len() >= self.capacity {
            self.items.remove(0);
        }
        self.items.push((key, value));
    }
}

/// Scans a 32-bit BGRA buffer and returns the tightest bounding box whose alpha
/// exceeds `alpha_threshold`.
#[must_use]
pub fn alpha_bounding_box(
    bgra: &[u8],
    width: u32,
    height: u32,
    alpha_threshold: u8,
) -> Option<AlphaBBox> {
    let expected = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if bgra.len() < expected || width == 0 || height == 0 {
        return None;
    }

    let mut min_x = width;
    let mut min_y = height;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let mut found = false;

    for y in 0..height {
        let row_offset = (y as usize) * (width as usize) * 4;
        for x in 0..width {
            let alpha = bgra[row_offset + (x as usize) * 4 + 3];
            if alpha > alpha_threshold {
                found = true;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x + 1);
                max_y = max_y.max(y + 1);
            }
        }
    }

    if found {
        Some(AlphaBBox {
            left: min_x,
            top: min_y,
            right: max_x,
            bottom: max_y,
        })
    } else {
        None
    }
}

/// Detects a small legacy glyph sitting inside a large transparent padded canvas
/// (e.g. a 16x16 or 32x32 icon inside a 256x256 `SHIL_JUMBO` slot).
#[must_use]
pub fn is_padded_glyph(width: u32, height: u32, bbox: AlphaBBox) -> bool {
    if width == 0 || height == 0 {
        return false;
    }
    bbox.width() * 2 < width && bbox.height() * 2 < height
}

/// Crops a 32-bit BGRA bitmap to `bbox`.
#[must_use]
pub fn crop_bgra(bgra: &[u8], width: u32, height: u32, bbox: AlphaBBox) -> Option<IconBitmap> {
    if bbox.right > width || bbox.bottom > height || bbox.width() == 0 || bbox.height() == 0 {
        return None;
    }
    let expected = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if bgra.len() < expected {
        return None;
    }

    let out_w = bbox.width();
    let out_h = bbox.height();
    let mut out = Vec::with_capacity((out_w as usize) * (out_h as usize) * 4);

    for y in bbox.top..bbox.bottom {
        let row_start = (y as usize) * (width as usize) * 4 + (bbox.left as usize) * 4;
        let row_end = row_start + (out_w as usize) * 4;
        out.extend_from_slice(&bgra[row_start..row_end]);
    }

    Some(IconBitmap {
        width: out_w,
        height: out_h,
        pixels: out,
    })
}

/// Extracts the relative logo path from an `AppxManifest.xml` snippet and picks
/// the highest-resolution PNG sibling (`targetsize-256`, `scale-400`, `scale-200`, ...).
#[must_use]
pub fn pick_best_uwp_logo(manifest_xml: &str, package_root: &Path) -> Option<PathBuf> {
    let rel = extract_xml_attr(manifest_xml, "Square44x44Logo")
        .or_else(|| extract_xml_attr(manifest_xml, "Square150x150Logo"))
        .or_else(|| extract_xml_tag_text(manifest_xml, "Logo"))?;

    let base_path = package_root.join(rel.replace('/', "\\"));
    let parent = base_path.parent()?;
    let stem = base_path
        .file_stem()?
        .to_string_lossy()
        .to_ascii_lowercase();
    let ext = base_path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_else(|| "png".to_owned());

    let preferred_qualifiers = [
        "targetsize-256",
        "scale-400",
        "scale-200",
        "scale-150",
        "scale-125",
        "scale-100",
    ];

    let mut best: Option<(usize, PathBuf)> = None;
    if let Ok(entries) = std::fs::read_dir(parent) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let lower = name.to_ascii_lowercase();
            if !lower.starts_with(&stem) || !lower.ends_with(&format!(".{ext}")) {
                continue;
            }
            let rank = preferred_qualifiers
                .iter()
                .position(|q| lower.contains(q))
                .unwrap_or(preferred_qualifiers.len());
            if best.as_ref().is_none_or(|(best_rank, _)| rank < *best_rank) {
                best = Some((rank, path));
            }
        }
    }

    best.map(|(_, p)| p)
        .or_else(|| base_path.is_file().then_some(base_path))
}

fn extract_xml_attr<'a>(xml: &'a str, attr: &str) -> Option<&'a str> {
    let needle = format!("{attr}=\"");
    let start = xml.find(&needle)? + needle.len();
    let rest = &xml[start..];
    let end = rest.find('"')?;
    let value = rest[..end].trim();
    (!value.is_empty()).then_some(value)
}

fn extract_xml_tag_text<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    let value = xml[start..end].trim();
    (!value.is_empty()).then_some(value)
}

/// Request sent to the background icon worker thread.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct IconRequest {
    pub hwnd: isize,
    pub pid: u32,
    pub group_key: String,
    pub exe_path: Option<String>,
    pub target_px: u32,
}

/// Result emitted back by the background icon worker thread.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct IconResult {
    pub key: IconCacheKey,
    pub bitmap: Option<IconBitmap>,
}

/// Handle to the off-thread 4-tier icon resolver and shared LRU cache.
#[allow(dead_code)]
pub struct IconResolver {
    req_tx: Option<SyncSender<IconRequest>>,
    cache: Arc<Mutex<LruCache<IconCacheKey, IconBitmap>>>,
    in_flight: Arc<Mutex<HashSet<IconCacheKey>>>,
    join: Option<JoinHandle<()>>,
}

impl IconResolver {
    /// Spawns the background icon extraction worker.
    #[allow(dead_code)]
    pub fn spawn(cache_capacity: usize, result_tx: SyncSender<IconResult>) -> Result<Self, String> {
        let (req_tx, req_rx) = mpsc::sync_channel::<IconRequest>(64);
        let cache = Arc::new(Mutex::new(LruCache::new(cache_capacity)));
        let in_flight = Arc::new(Mutex::new(HashSet::new()));

        let worker_cache = Arc::clone(&cache);
        let worker_in_flight = Arc::clone(&in_flight);

        let join = thread::Builder::new()
            .name("glassalt-icons".to_owned())
            .spawn(move || {
                let _com = ComGuard::init_sta();
                while let Ok(req) = req_rx.recv() {
                    let key = IconCacheKey {
                        group_key: req.group_key.clone(),
                        target_px: req.target_px,
                    };

                    let bitmap = resolve_icon_4_tier(&req);

                    if let Some(ref bmp) = bitmap
                        && let Ok(mut c) = worker_cache.lock()
                    {
                        c.insert(key.clone(), bmp.clone());
                    }

                    if let Ok(mut pending) = worker_in_flight.lock() {
                        pending.remove(&key);
                    }

                    let _ = result_tx.try_send(IconResult { key, bitmap });
                }
            })
            .map_err(|e| format!("failed to spawn icon worker: {e}"))?;

        Ok(Self {
            req_tx: Some(req_tx),
            cache,
            in_flight,
            join: Some(join),
        })
    }

    /// Returns a cached bitmap if already resolved (promoting it in the LRU cache).
    #[allow(dead_code)]
    #[must_use]
    pub fn get_cached(&self, group_key: &str, target_px: u32) -> Option<IconBitmap> {
        let key = IconCacheKey {
            group_key: group_key.to_owned(),
            target_px,
        };
        let mut cache = self.cache.lock().ok()?;
        cache.get(&key).cloned()
    }

    /// Schedules asynchronous resolution if the key is neither cached nor in flight.
    /// Strictly non-blocking (`try_send`).
    #[allow(dead_code)]
    pub fn request(&self, req: IconRequest) {
        let key = IconCacheKey {
            group_key: req.group_key.clone(),
            target_px: req.target_px,
        };

        if let Ok(mut cache) = self.cache.lock()
            && cache.get(&key).is_some()
        {
            return;
        }

        if let Ok(mut pending) = self.in_flight.lock()
            && !pending.insert(key.clone())
        {
            return;
        }

        if let Some(ref tx) = self.req_tx
            && tx.try_send(req).is_err()
            && let Ok(mut pending) = self.in_flight.lock()
        {
            pending.remove(&key);
        }
    }
}

impl Drop for IconResolver {
    fn drop(&mut self) {
        self.req_tx.take();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

struct ComGuard(bool);

impl ComGuard {
    fn init_sta() -> Self {
        // SAFETY: Balanced with `CoUninitialize` only when initialization succeeds.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self(hr.is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: `CoInitializeEx` succeeded on this thread.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct ProcessHandle(HANDLE);

impl Drop for ProcessHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Owned handle from `OpenProcess`.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct BitmapGuard(HBITMAP);

impl Drop for BitmapGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Owned `HBITMAP`.
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0.0));
            }
        }
    }
}

struct IconGuard(HICON);

impl Drop for IconGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Owned `HICON` returned by `IImageList::GetIcon`.
            unsafe {
                let _ = DestroyIcon(self.0);
            }
        }
    }
}

fn resolve_icon_4_tier(req: &IconRequest) -> Option<IconBitmap> {
    // Tier 1: Packaged UWP / MSIX PNG via WIC.
    if let Some(bmp) = tier1_uwp_manifest_png(req.pid) {
        return Some(bmp);
    }

    // Tier 2: Modern desktop & PWA windows via `IShellItemImageFactory`.
    if let Some(ref exe) = req.exe_path
        && let Some(bmp) = tier2_shell_item_image_factory(exe)
    {
        return Some(bmp);
    }

    // Tier 3: Classic Win32 `.exe` via `SHIL_JUMBO` (with alpha bbox crop/check).
    let mut padded_tier3: Option<IconBitmap> = None;
    if let Some(ref exe) = req.exe_path
        && let Some(bmp) = tier3_shil_jumbo(exe)
    {
        if let Some(bbox) = alpha_bounding_box(&bmp.pixels, bmp.width, bmp.height, 8) {
            if is_padded_glyph(bmp.width, bmp.height, bbox) {
                let cropped = crop_bgra(&bmp.pixels, bmp.width, bmp.height, bbox);
                if let Some(c) = cropped {
                    if c.width >= 32 || c.height >= 32 {
                        return Some(c);
                    }
                    padded_tier3 = Some(c);
                }
            } else {
                return Some(bmp);
            }
        }
    }

    // Tier 4: Window-class fallback (`WM_GETICON` 50 ms timeout -> `GCLP_HICON`).
    if let Some(bmp) = tier4_wm_geticon_or_class(HWND(req.hwnd as *mut _)) {
        return Some(bmp);
    }

    padded_tier3
}

/// Tier 1: Resolve packaged UWP/MSIX `AppxManifest.xml` logo and decode via WIC.
fn tier1_uwp_manifest_png(pid: u32) -> Option<IconBitmap> {
    if pid == 0 {
        return None;
    }
    let package_root = query_package_root(pid)?;
    let manifest = std::fs::read_to_string(package_root.join("AppxManifest.xml")).ok()?;
    let logo_path = pick_best_uwp_logo(&manifest, &package_root)?;
    decode_image_wic(&logo_path)
}

fn query_package_root(pid: u32) -> Option<PathBuf> {
    // SAFETY: Querying package full name & install path using limited process rights.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let _guard = ProcessHandle(handle);

        let mut name_len: u32 = 0;
        let _ = GetPackageFullName(handle, &raw mut name_len, None);
        if name_len == 0 {
            return None;
        }
        let mut name_buf = vec![0u16; name_len as usize];
        let err = GetPackageFullName(
            handle,
            &raw mut name_len,
            Some(windows::core::PWSTR(name_buf.as_mut_ptr())),
        );
        if err.0 != 0 {
            return None;
        }

        let pkg_name = PCWSTR(name_buf.as_ptr());
        let mut path_len: u32 = 0;
        let _ = GetPackagePathByFullName(pkg_name, &raw mut path_len, None);
        if path_len == 0 {
            return None;
        }
        let mut path_buf = vec![0u16; path_len as usize];
        let err = GetPackagePathByFullName(
            pkg_name,
            &raw mut path_len,
            Some(windows::core::PWSTR(path_buf.as_mut_ptr())),
        );
        if err.0 != 0 {
            return None;
        }
        let trimmed_len = path_buf
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(path_buf.len());
        Some(PathBuf::from(String::from_utf16_lossy(
            &path_buf[..trimmed_len],
        )))
    }
}

fn decode_image_wic(path: &Path) -> Option<IconBitmap> {
    // SAFETY: Standard WIC decode pipeline into 32-bit premultiplied BGRA.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let path_h = HSTRING::from(path.as_os_str());
        let decoder = factory
            .CreateDecoderFromFilename(
                &path_h,
                None,
                windows::Win32::Foundation::GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let converter = factory.CreateFormatConverter().ok()?;
        let source: IWICBitmapSource = windows::core::Interface::cast(&frame).ok()?;
        converter
            .Initialize(
                &source,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;

        let mut width = 0u32;
        let mut height = 0u32;
        converter.GetSize(&raw mut width, &raw mut height).ok()?;
        if width == 0 || height == 0 {
            return None;
        }

        let stride = width.checked_mul(4)?;
        let size = stride.checked_mul(height)? as usize;
        let mut pixels = vec![0u8; size];
        converter
            .CopyPixels(std::ptr::null(), stride, &mut pixels)
            .ok()?;

        Some(IconBitmap {
            width,
            height,
            pixels,
        })
    }
}

/// Tier 2: `IShellItemImageFactory::GetImage(256, 256, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK)`.
fn tier2_shell_item_image_factory(exe_path: &str) -> Option<IconBitmap> {
    // SAFETY: Creating a shell item from the normalized executable path.
    unsafe {
        let path_h = HSTRING::from(exe_path);
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(&path_h, None).ok()?;
        let hbitmap = factory
            .GetImage(
                SIZE { cx: 256, cy: 256 },
                SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK,
            )
            .ok()?;
        let _guard = BitmapGuard(hbitmap);
        hbitmap_to_bgra(hbitmap)
    }
}

/// Tier 3: `SHGetFileInfoW(SHGFI_SYSICONINDEX)` -> `SHGetImageList(SHIL_JUMBO)`.
fn tier3_shil_jumbo(exe_path: &str) -> Option<IconBitmap> {
    // SAFETY: Querying system image list index for the executable path.
    unsafe {
        let path_h = HSTRING::from(exe_path);
        let mut shfi = SHFILEINFOW::default();
        let res = SHGetFileInfoW(
            &path_h,
            windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&raw mut shfi),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX,
        );
        if res == 0 {
            return None;
        }

        for list_id in [SHIL_JUMBO, SHIL_EXTRALARGE] {
            if let Ok(image_list) = SHGetImageList::<IImageList>(list_id as i32)
                && let Ok(hicon) = image_list.GetIcon(shfi.iIcon, ILD_TRANSPARENT.0)
            {
                let _guard = IconGuard(hicon);
                if let Some(bmp) = hicon_to_bgra(hicon) {
                    return Some(bmp);
                }
            }
        }
        None
    }
}

/// Tier 4: `SendMessageTimeoutW(WM_GETICON, ICON_BIG, 50 ms)` -> `GetClassLongPtrW(GCLP_HICON)`.
fn tier4_wm_geticon_or_class(hwnd: HWND) -> Option<IconBitmap> {
    if hwnd.is_invalid() {
        return None;
    }
    // SAFETY: Querying the window icon with a 50 ms abort timeout so hung apps never stall.
    unsafe {
        let mut result: usize = 0;
        let sent = SendMessageTimeoutW(
            hwnd,
            WM_GETICON,
            WPARAM(ICON_BIG as usize),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            50,
            Some(&raw mut result),
        );
        let raw_icon = if sent.0 != 0 && result != 0 {
            result
        } else {
            GetClassLongPtrW(hwnd, GCLP_HICON)
        };
        if raw_icon == 0 {
            return None;
        }
        // Do not destroy icons owned by another process's window/class.
        hicon_to_bgra(HICON(raw_icon as *mut _))
    }
}

fn hicon_to_bgra(hicon: HICON) -> Option<IconBitmap> {
    // SAFETY: Extracting the color bitmap from an `HICON` and freeing temporary copies.
    unsafe {
        let mut info = ICONINFO::default();
        GetIconInfo(hicon, &raw mut info).ok()?;
        let _color_guard = BitmapGuard(info.hbmColor);
        let _mask_guard = BitmapGuard(info.hbmMask);
        if info.hbmColor.is_invalid() {
            return None;
        }
        hbitmap_to_bgra(info.hbmColor)
    }
}

fn hbitmap_to_bgra(hbitmap: HBITMAP) -> Option<IconBitmap> {
    // SAFETY: Reading top-down 32-bit BGRA bits via `GetDIBits`.
    unsafe {
        let mut bm = BITMAP::default();
        let got = GetObjectW(
            HGDIOBJ(hbitmap.0),
            size_of::<BITMAP>() as i32,
            Some((&raw mut bm).cast()),
        );
        if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
            return None;
        }

        let width = bm.bmWidth as u32;
        let height = bm.bmHeight as u32;
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: bm.bmWidth,
                biHeight: -bm.bmHeight, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }

        let mut pixels = vec![0u8; (width as usize) * (height as usize) * 4];
        let lines = GetDIBits(
            dc,
            hbitmap,
            0,
            height,
            Some(pixels.as_mut_ptr().cast()),
            &raw mut bi,
            DIB_RGB_COLORS,
        );
        let _ = DeleteDC(dc);

        if lines == 0 {
            return None;
        }

        Some(IconBitmap {
            width,
            height,
            pixels,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lru_cache_hits_and_evicts_oldest() {
        let mut cache = LruCache::new(2);
        cache.insert("a", 1);
        cache.insert("b", 2);
        assert_eq!(cache.len(), 2);

        // Accessing "a" promotes it so "b" becomes least recently used.
        assert_eq!(cache.get(&"a"), Some(&1));

        cache.insert("c", 3);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.get(&"b"), None);
        assert_eq!(cache.get(&"a"), Some(&1));
        assert_eq!(cache.get(&"c"), Some(&3));
    }

    #[test]
    fn alpha_bbox_detects_and_crops_padded_glyph() {
        // 8x8 transparent canvas with a 2x2 opaque glyph at (3..5, 3..5).
        let (w, h) = (8u32, 8u32);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        for y in 3..5 {
            for x in 3..5 {
                let idx = ((y * w + x) * 4) as usize;
                buf[idx] = 0xFF; // B
                buf[idx + 1] = 0x80; // G
                buf[idx + 2] = 0x40; // R
                buf[idx + 3] = 0xFF; // A
            }
        }

        let bbox = alpha_bounding_box(&buf, w, h, 8).expect("glyph must be found");
        assert_eq!(
            bbox,
            AlphaBBox {
                left: 3,
                top: 3,
                right: 5,
                bottom: 5,
            }
        );
        assert!(is_padded_glyph(w, h, bbox));

        let cropped = crop_bgra(&buf, w, h, bbox).expect("crop must succeed");
        assert_eq!(cropped.width, 2);
        assert_eq!(cropped.height, 2);
        assert_eq!(cropped.pixels.len(), 16);
        assert_eq!(&cropped.pixels[0..4], &[0xFF, 0x80, 0x40, 0xFF]);
    }

    #[test]
    fn alpha_bbox_returns_none_for_fully_transparent_buffer() {
        let buf = vec![0u8; 4 * 4 * 4];
        assert_eq!(alpha_bounding_box(&buf, 4, 4, 8), None);
    }

    #[test]
    fn uwp_logo_picker_prefers_highest_scale_and_targetsize() {
        let dir = std::env::temp_dir().join(format!("glassalt_uwp_test_{}", std::process::id()));
        let assets = dir.join("Assets");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&assets).expect("create temp assets dir");

        std::fs::write(assets.join("AppIcon.scale-100.png"), b"100").unwrap();
        std::fs::write(assets.join("AppIcon.scale-200.png"), b"200").unwrap();
        std::fs::write(assets.join("AppIcon.targetsize-256.png"), b"256").unwrap();

        let manifest = r#"
            <Package>
              <Applications>
                <Application>
                  <uap:VisualElements Square44x44Logo="Assets\AppIcon.png" />
                </Application>
              </Applications>
            </Package>
        "#;

        let picked = pick_best_uwp_logo(manifest, &dir).expect("should find logo");
        assert!(
            picked
                .file_name()
                .unwrap()
                .to_string_lossy()
                .contains("targetsize-256")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
