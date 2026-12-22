use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, RPC_E_CHANGED_MODE, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize, IPersistFile, STGM_READWRITE,
};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Shell::{
    IShellLinkW, SHCNE_UPDATEITEM, SHCNF_PATHW, SHChangeNotify, SLGP_RAWPATH, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconFromResourceEx, DestroyIcon, GCLP_HICON, GCLP_HICONSM, GetSystemMetrics, HICON,
    ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, LR_SHARED, LoadImageW, SM_CXICON,
    SM_CXSMICON, SM_CYICON, SM_CYSMICON, SendMessageW, SetClassLongPtrW, WM_GETICON, WM_SETICON,
};
use windows::core::{BOOL, Interface, PCWSTR};

/// Multi-resolution Windows icon (16..256px) embedded as a fallback when the
/// running PE lacks resource `#1` (e.g. unit tests or non-resource builds).
const EMBEDDED_GESTU_ICO: &[u8] = include_bytes!("../../../assets/icons/gestu.ico");

/// Process-lifetime cache of fallback `HICON` handles created from
/// `EMBEDDED_GESTU_ICO`, keyed by `(width, height)`. Prevents handle leaks on
/// repeated calls while keeping handles valid for as long as windows reference them.
static FALLBACK_ICON_CACHE: OnceLock<Mutex<HashMap<(i32, i32), isize>>> = OnceLock::new();

/// Tracks the last DPI at which `apply_window_icon` applied icons to an HWND so
/// repeated `apply_dwm_chrome` calls stay idempotent without redundant messages.
static APPLIED_ICON_DPI: OnceLock<Mutex<HashMap<isize, u32>>> = OnceLock::new();

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(lp_module_name: *const u16) -> *mut core::ffi::c_void;
}

fn rgb_to_colorref(rgb: u32) -> u32 {
    let r = (rgb >> 16) & 0xFF;
    let g = (rgb >> 8) & 0xFF;
    let b = rgb & 0xFF;
    (b << 16) | (g << 8) | r
}

#[derive(Debug, Clone, Copy)]
struct IcoFrame<'a> {
    width: i32,
    height: i32,
    bit_count: u16,
    data: &'a [u8],
}

fn parse_ico_frames(ico_bytes: &[u8]) -> Option<Vec<IcoFrame<'_>>> {
    if ico_bytes.len() < 6 {
        return None;
    }
    let reserved = u16::from_le_bytes([ico_bytes[0], ico_bytes[1]]);
    let ico_type = u16::from_le_bytes([ico_bytes[2], ico_bytes[3]]);
    let count = u16::from_le_bytes([ico_bytes[4], ico_bytes[5]]) as usize;
    if reserved != 0 || ico_type != 1 || count == 0 {
        return None;
    }
    let dir_end = 6usize.checked_add(count.checked_mul(16)?)?;
    if ico_bytes.len() < dir_end {
        return None;
    }

    let mut frames = Vec::with_capacity(count);
    for i in 0..count {
        let off = 6 + i * 16;
        let raw_w = ico_bytes[off];
        let raw_h = ico_bytes[off + 1];
        let width = if raw_w == 0 { 256 } else { raw_w as i32 };
        let height = if raw_h == 0 { 256 } else { raw_h as i32 };
        let bit_count = u16::from_le_bytes([ico_bytes[off + 6], ico_bytes[off + 7]]);
        let size = u32::from_le_bytes([
            ico_bytes[off + 8],
            ico_bytes[off + 9],
            ico_bytes[off + 10],
            ico_bytes[off + 11],
        ]) as usize;
        let data_off = u32::from_le_bytes([
            ico_bytes[off + 12],
            ico_bytes[off + 13],
            ico_bytes[off + 14],
            ico_bytes[off + 15],
        ]) as usize;
        let data_end = data_off.checked_add(size)?;
        if size == 0 || data_end > ico_bytes.len() {
            return None;
        }
        frames.push(IcoFrame {
            width,
            height,
            bit_count,
            data: &ico_bytes[data_off..data_end],
        });
    }
    Some(frames)
}

fn select_ico_frame(ico_bytes: &[u8], target_w: i32, target_h: i32) -> Option<IcoFrame<'_>> {
    let frames = parse_ico_frames(ico_bytes)?;
    let target_w = target_w.max(1);
    let target_h = target_h.max(1);

    // 1. Exact size match (highest bit depth first).
    if let Some(exact) = frames
        .iter()
        .copied()
        .filter(|f| f.width == target_w && f.height == target_h)
        .max_by_key(|f| f.bit_count)
    {
        return Some(exact);
    }

    // 2. Smallest frame at least as large as target (clean downscale).
    if let Some(larger) = frames
        .iter()
        .copied()
        .filter(|f| f.width >= target_w && f.height >= target_h)
        .min_by_key(|f| (f.width * f.height, std::cmp::Reverse(f.bit_count)))
    {
        return Some(larger);
    }

    // 3. Largest available frame.
    frames
        .into_iter()
        .max_by_key(|f| (f.width * f.height, f.bit_count))
}

struct OwnedHicon(HICON);

impl OwnedHicon {
    fn into_raw(self) -> HICON {
        let h = self.0;
        std::mem::forget(self);
        h
    }
}

impl Drop for OwnedHicon {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = DestroyIcon(self.0);
            }
        }
    }
}

fn create_hicon_from_ico_bytes(ico_bytes: &[u8], cx: i32, cy: i32) -> Option<OwnedHicon> {
    let frame = select_ico_frame(ico_bytes, cx, cy)?;
    let hicon = unsafe {
        CreateIconFromResourceEx(
            frame.data,
            true,
            0x0003_0000,
            cx.max(1),
            cy.max(1),
            LR_DEFAULTCOLOR,
        )
    }
    .ok()?;
    if hicon.0.is_null() {
        return None;
    }
    Some(OwnedHicon(hicon))
}

fn load_process_icon_for_size(cx: i32, cy: i32) -> Option<HICON> {
    let cx = cx.max(1);
    let cy = cy.max(1);

    // Prefer the exe's embedded Win32 RT_GROUP_ICON resource (#1, compiled from gestu.ico)
    // with LR_SHARED so Windows owns and caches the handle per (module, id, size).
    unsafe {
        let module = GetModuleHandleW(std::ptr::null());
        if !module.is_null()
            && let Ok(handle) = LoadImageW(
                Some(HINSTANCE(module)),
                PCWSTR(1 as *const u16),
                IMAGE_ICON,
                cx,
                cy,
                LR_SHARED,
            )
            && !handle.0.is_null()
        {
            return Some(HICON(handle.0));
        }
    }

    // Fallback when resource #1 is absent: decode directly from embedded gestu.ico bytes
    // and cache per (cx, cy) for the process lifetime so handles are neither leaked nor
    // destroyed while referenced by an HWND or window class.
    let cache = FALLBACK_ICON_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&raw) = guard.get(&(cx, cy))
        && raw != 0
    {
        return Some(HICON(raw as *mut core::ffi::c_void));
    }
    let created = create_hicon_from_ico_bytes(EMBEDDED_GESTU_ICO, cx, cy)?.into_raw();
    guard.insert((cx, cy), created.0 as isize);
    Some(created)
}

/// Applies DPI-matched Gestu big (`ICON_BIG`, taskbar/Alt+Tab) and small
/// (`ICON_SMALL`, titlebar/small icons) icons to `hwnd_raw` via `WM_SETICON`
/// and updates `GCLP_HICON` / `GCLP_HICONSM`.
///
/// Loads from the executable's embedded resource `#1` (`LR_SHARED`) and falls
/// back to decoding the bundled multi-resolution `gestu.ico` if resource `#1`
/// is unavailable. Returns `true` when both big and small icons are applied.
pub fn apply_window_icon(hwnd_raw: isize) -> bool {
    if hwnd_raw == 0 {
        return false;
    }
    let hwnd = HWND(hwnd_raw as *mut std::ffi::c_void);
    let dpi = unsafe {
        let d = GetDpiForWindow(hwnd);
        if d == 0 { 96 } else { d }
    };

    let applied_cache = APPLIED_ICON_DPI.get_or_init(|| Mutex::new(HashMap::new()));
    {
        let guard = applied_cache.lock().unwrap_or_else(|e| e.into_inner());
        if guard.get(&hwnd_raw).copied() == Some(dpi) {
            let has_big =
                unsafe { SendMessageW(hwnd, WM_GETICON, Some(WPARAM(ICON_BIG as usize)), None).0 }
                    != 0;
            let has_small = unsafe {
                SendMessageW(hwnd, WM_GETICON, Some(WPARAM(ICON_SMALL as usize)), None).0
            } != 0;
            if has_big && has_small {
                return true;
            }
        }
    }

    let (cx_big, cy_big, cx_sm, cy_sm) = unsafe {
        let mut bx = GetSystemMetricsForDpi(SM_CXICON, dpi);
        let mut by = GetSystemMetricsForDpi(SM_CYICON, dpi);
        let mut sx = GetSystemMetricsForDpi(SM_CXSMICON, dpi);
        let mut sy = GetSystemMetricsForDpi(SM_CYSMICON, dpi);
        if bx <= 0 {
            bx = GetSystemMetrics(SM_CXICON).max(32);
        }
        if by <= 0 {
            by = GetSystemMetrics(SM_CYICON).max(32);
        }
        if sx <= 0 {
            sx = GetSystemMetrics(SM_CXSMICON).max(16);
        }
        if sy <= 0 {
            sy = GetSystemMetrics(SM_CYSMICON).max(16);
        }
        (bx, by, sx, sy)
    };

    let big = load_process_icon_for_size(cx_big, cy_big);
    let small = load_process_icon_for_size(cx_sm, cy_sm);

    unsafe {
        if let Some(h) = big {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(h.0 as isize)),
            );
            let _ = SetClassLongPtrW(hwnd, GCLP_HICON, h.0 as isize);
        }
        if let Some(h) = small {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(h.0 as isize)),
            );
            let _ = SetClassLongPtrW(hwnd, GCLP_HICONSM, h.0 as isize);
        }
    }

    let ok = big.is_some() && small.is_some();
    if ok {
        let mut guard = applied_cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(hwnd_raw, dpi);
    }
    ok
}

/// Applies Windows 11 DWM dark mode, rounded corners, caption, text, and border colors to `hwnd`,
/// and ensures the DPI-matched application window icons (`ICON_BIG` & `ICON_SMALL`) are set.
pub fn apply_dwm_chrome(
    hwnd_raw: isize,
    is_dark: bool,
    caption_rgb: u32,
    text_rgb: u32,
    border_rgb: u32,
) {
    if hwnd_raw == 0 {
        return;
    }
    let _ = apply_window_icon(hwnd_raw);
    let hwnd = HWND(hwnd_raw as *mut std::ffi::c_void);
    let dark_val: BOOL = if is_dark { BOOL(1) } else { BOOL(0) };
    let corner = DWMWCP_ROUND;
    let cap = rgb_to_colorref(caption_rgb);
    let txt = rgb_to_colorref(text_rgb);
    let brd = rgb_to_colorref(border_rgb);

    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark_val as *const BOOL).cast(),
            std::mem::size_of::<BOOL>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            std::ptr::from_ref(&corner).cast(),
            std::mem::size_of_val(&corner) as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR,
            (&cap as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TEXT_COLOR,
            (&txt as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&brd as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
    }
}

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_buf_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn expand_known_env_prefix(path: &str) -> PathBuf {
    let lower = path.to_ascii_lowercase();
    for var in ["appdata", "localappdata", "userprofile"] {
        let prefix = format!("%{var}%");
        if lower.starts_with(&prefix)
            && let Ok(val) = std::env::var(var)
        {
            let rest = path[prefix.len()..].trim_start_matches(['\\', '/']);
            return PathBuf::from(val).join(rest);
        }
    }
    PathBuf::from(path)
}

fn should_repair_msi_icon_location(target: &str, icon_path: &str) -> bool {
    if target.is_empty() || icon_path.is_empty() {
        return false;
    }
    let target_path = Path::new(target);
    let is_gestu_exe = target_path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("gestu.exe"));
    if !is_gestu_exe || !target_path.is_file() {
        return false;
    }
    let norm_icon = icon_path.replace('/', "\\").to_ascii_lowercase();
    if !norm_icon.contains("\\microsoft\\installer\\") {
        return false;
    }
    !expand_known_env_prefix(icon_path).exists()
}

struct ComScope {
    should_uninit: bool,
}

impl ComScope {
    fn enter() -> Option<Self> {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_ok() {
            Some(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            Some(Self {
                should_uninit: false,
            })
        } else {
            None
        }
    }
}

impl Drop for ComScope {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe { CoUninitialize() };
        }
    }
}

/// Repairs a single `.lnk` shortcut if it targets an existing `Gestu.exe` and
/// its `IconLocation` points into a deleted `%APPDATA%\Microsoft\Installer\{GUID}\`
/// MSI cache directory (which turns pinned Windows taskbar icons into a blank
/// white page after an MSI upgrade).
///
/// Returns `true` if the shortcut was updated and saved.
pub fn repair_shortcut_if_stale_msi_icon(lnk_path: &Path) -> bool {
    if !lnk_path.is_file() {
        return false;
    }
    let Some(_com) = ComScope::enter() else {
        return false;
    };

    unsafe {
        let Ok(link): windows::core::Result<IShellLinkW> =
            CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
        else {
            return false;
        };
        let Ok(persist): windows::core::Result<IPersistFile> = link.cast() else {
            return false;
        };
        let lnk_str = lnk_path.to_string_lossy();
        let lnk_w = wide_null(&lnk_str);
        if persist
            .Load(PCWSTR(lnk_w.as_ptr()), STGM_READWRITE)
            .is_err()
        {
            return false;
        }

        let mut target_buf = vec![0u16; 1024];
        if link
            .GetPath(&mut target_buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)
            .is_err()
        {
            return false;
        }
        let mut target = wide_buf_to_string(&target_buf);
        if target.is_empty() {
            let _ = link.GetPath(&mut target_buf, std::ptr::null_mut(), 0);
            target = wide_buf_to_string(&target_buf);
        }

        let mut icon_buf = vec![0u16; 1024];
        let mut icon_idx: i32 = 0;
        if link.GetIconLocation(&mut icon_buf, &mut icon_idx).is_err() {
            return false;
        }
        let icon_path = wide_buf_to_string(&icon_buf);

        if !should_repair_msi_icon_location(&target, &icon_path) {
            return false;
        }

        let target_w = wide_null(&target);
        if link.SetIconLocation(PCWSTR(target_w.as_ptr()), 0).is_err() {
            return false;
        }
        if persist.Save(PCWSTR(lnk_w.as_ptr()), true).is_err() {
            return false;
        }

        SHChangeNotify(
            SHCNE_UPDATEITEM,
            SHCNF_PATHW,
            Some(lnk_w.as_ptr().cast()),
            None,
        );
        true
    }
}

/// Checks the user's pinned Taskbar, Start Menu, and Desktop `Gestu.lnk`
/// shortcuts and repairs any whose `IconLocation` still points to a deleted
/// previous-version MSI installer cache folder.
pub fn repair_stale_msi_shortcut_icons() -> usize {
    let mut candidates = Vec::new();
    if let Ok(appdata) = std::env::var("APPDATA") {
        let base = PathBuf::from(appdata);
        candidates.push(
            base.join("Microsoft")
                .join("Internet Explorer")
                .join("Quick Launch")
                .join("User Pinned")
                .join("TaskBar")
                .join("Gestu.lnk"),
        );
        candidates.push(
            base.join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
                .join("Gestu")
                .join("Gestu.lnk"),
        );
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        candidates.push(PathBuf::from(profile).join("Desktop").join("Gestu.lnk"));
    }

    let mut repaired = 0;
    for path in candidates {
        if repair_shortcut_if_stale_msi_icon(&path) {
            repaired += 1;
        }
    }
    repaired
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::{BITMAP, DeleteObject, GetObjectW};
    use windows::Win32::UI::WindowsAndMessaging::{GetIconInfo, ICONINFO};

    fn hicon_dimensions(hicon: HICON) -> Option<(i32, i32)> {
        unsafe {
            let mut info = ICONINFO::default();
            GetIconInfo(hicon, &mut info).ok()?;
            let mut bm = BITMAP::default();
            let got = if !info.hbmColor.is_invalid() {
                GetObjectW(
                    info.hbmColor.into(),
                    std::mem::size_of::<BITMAP>() as i32,
                    Some((&mut bm as *mut BITMAP).cast()),
                ) > 0
            } else {
                false
            };
            if !info.hbmColor.is_invalid() {
                let _ = DeleteObject(info.hbmColor.into());
            }
            if !info.hbmMask.is_invalid() {
                let _ = DeleteObject(info.hbmMask.into());
            }
            got.then_some((bm.bmWidth, bm.bmHeight))
        }
    }

    fn create_test_lnk(lnk_path: &Path, target: &Path, icon_path: &str, desc: &str) {
        let _com = ComScope::enter().expect("COM init");
        unsafe {
            let link: IShellLinkW =
                CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).expect("ShellLink");
            let target_w = wide_null(&target.to_string_lossy());
            let icon_w = wide_null(icon_path);
            let desc_w = wide_null(desc);
            link.SetPath(PCWSTR(target_w.as_ptr())).expect("SetPath");
            link.SetIconLocation(PCWSTR(icon_w.as_ptr()), 0)
                .expect("SetIconLocation");
            link.SetDescription(PCWSTR(desc_w.as_ptr()))
                .expect("SetDescription");
            let persist: IPersistFile = link.cast().expect("IPersistFile");
            let lnk_w = wide_null(&lnk_path.to_string_lossy());
            persist
                .Save(PCWSTR(lnk_w.as_ptr()), true)
                .expect("Save .lnk");
        }
    }

    fn read_test_lnk(lnk_path: &Path) -> (String, i32, String) {
        let _com = ComScope::enter().expect("COM init");
        unsafe {
            let link: IShellLinkW =
                CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).expect("ShellLink");
            let persist: IPersistFile = link.cast().expect("IPersistFile");
            let lnk_w = wide_null(&lnk_path.to_string_lossy());
            persist
                .Load(
                    PCWSTR(lnk_w.as_ptr()),
                    windows::Win32::System::Com::STGM_READ,
                )
                .expect("Load .lnk");
            let mut icon_buf = vec![0u16; 1024];
            let mut icon_idx = -1;
            link.GetIconLocation(&mut icon_buf, &mut icon_idx)
                .expect("GetIconLocation");
            let mut desc_buf = vec![0u16; 256];
            link.GetDescription(&mut desc_buf).expect("GetDescription");
            (
                wide_buf_to_string(&icon_buf),
                icon_idx,
                wide_buf_to_string(&desc_buf),
            )
        }
    }

    #[test]
    fn embedded_ico_contains_standard_windows_resolutions() {
        let frames = parse_ico_frames(EMBEDDED_GESTU_ICO).expect("valid ICO directory");
        let sizes: Vec<(i32, i32)> = frames.iter().map(|f| (f.width, f.height)).collect();
        for expected in [16, 24, 32, 48, 64, 128, 256] {
            assert!(
                sizes.contains(&(expected, expected)),
                "gestu.ico missing {expected}x{expected} frame; found {sizes:?}"
            );
        }
        assert!(frames.iter().all(|f| !f.data.is_empty()));
    }

    #[test]
    fn embedded_ico_decodes_valid_win32_hicons_for_standard_dpi_sizes() {
        for size in [16, 24, 32, 48, 64] {
            let icon = create_hicon_from_ico_bytes(EMBEDDED_GESTU_ICO, size, size)
                .unwrap_or_else(|| panic!("expected valid HICON for {size}x{size}"));
            let dims = hicon_dimensions(icon.0).expect("GetIconInfo bitmap dims");
            assert_eq!(dims, (size, size), "decoded HICON dimensions must match");
        }
    }

    #[test]
    fn stale_msi_shortcut_repair_heals_broken_installer_icon_and_preserves_healthy_shortcuts() {
        let dir = std::env::temp_dir().join(format!(
            "gestu_lnk_repair_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let fake_exe = dir.join("Gestu.exe");
        std::fs::write(&fake_exe, b"MZ").unwrap();
        let other_exe = dir.join("OtherApp.exe");
        std::fs::write(&other_exe, b"MZ").unwrap();

        let dead_msi_icon = dir
            .join("Microsoft")
            .join("Installer")
            .join("{00000000-0000-0000-0000-000000000000}")
            .join("GestuIcon.ico");

        // 1. Broken pinned Gestu.lnk pointing at deleted MSI icon cache -> repaired.
        let broken_lnk = dir.join("GestuBroken.lnk");
        create_test_lnk(
            &broken_lnk,
            &fake_exe,
            &dead_msi_icon.to_string_lossy(),
            "Gestu - AI Assistant for Windows 11",
        );
        assert!(
            repair_shortcut_if_stale_msi_icon(&broken_lnk),
            "stale MSI shortcut icon should be repaired"
        );
        let (repaired_icon, idx, desc) = read_test_lnk(&broken_lnk);
        assert!(
            repaired_icon.eq_ignore_ascii_case(&fake_exe.to_string_lossy()),
            "repaired IconLocation should point to Gestu.exe, got {repaired_icon}"
        );
        assert_eq!(idx, 0);
        assert_eq!(desc, "Gestu - AI Assistant for Windows 11");
        assert!(
            !repair_shortcut_if_stale_msi_icon(&broken_lnk),
            "second pass must be a no-op once repaired"
        );

        // 2. Healthy Gestu.lnk pointing to existing icon -> untouched.
        let healthy_lnk = dir.join("GestuHealthy.lnk");
        create_test_lnk(
            &healthy_lnk,
            &fake_exe,
            &fake_exe.to_string_lossy(),
            "Gestu Healthy",
        );
        assert!(!repair_shortcut_if_stale_msi_icon(&healthy_lnk));

        // 3. Unrelated app shortcut with missing MSI icon -> untouched.
        let other_lnk = dir.join("OtherBroken.lnk");
        create_test_lnk(
            &other_lnk,
            &other_exe,
            &dead_msi_icon.to_string_lossy(),
            "Other App",
        );
        assert!(!repair_shortcut_if_stale_msi_icon(&other_lnk));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
