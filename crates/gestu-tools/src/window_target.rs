//! Opaque, conversation-scoped window references and native Windows OS/window/app helpers.
//! Never accept raw handles from a model.
use super::*;
use crate::control;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{
            CloseHandle, ERROR_ACCESS_DENIED, GetLastError, HANDLE, POINT, PROPERTYKEY, RECT,
            WPARAM,
        },
        Graphics::{
            Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
            Gdi::{
                EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST,
                MONITORINFO, MonitorFromWindow,
            },
        },
        Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED,
                COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
                CoUninitialize,
            },
            Registry::{
                HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_EXPAND_SZ, REG_SZ,
                REG_VALUE_TYPE, RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW,
            },
            Threading::{
                AttachThreadInput, GetCurrentProcess, GetCurrentThreadId, OpenProcess,
                OpenProcessToken, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                QueryFullProcessImageNameW,
            },
        },
        UI::{
            Accessibility::{
                CUIAutomation, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationElement,
                TreeScope_Element, UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId,
                UIA_ClassNamePropertyId, UIA_ControlTypePropertyId, UIA_IsEnabledPropertyId,
                UIA_IsOffscreenPropertyId, UIA_NamePropertyId,
            },
            HiDpi::GetDpiForWindow,
            Shell::{
                AO_NONE, ApplicationActivationManager, BHID_EnumItems, FOLDERID_AppsFolder,
                IApplicationActivationManager, IEnumShellItems, IShellItem, IShellItem2,
                KF_FLAG_DEFAULT, SHGetKnownFolderItem, SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY,
                SIGDN_PARENTRELATIVEPARSING, ShellExecuteW,
            },
            WindowsAndMessaging::*,
        },
    },
    core::{BOOL, GUID, Interface, PCWSTR, PWSTR, w},
};

const WINDOW_CACHE_LIMIT: usize = 256;
const UIPI_ERROR_MSG: &str = "Target window is running elevated (Administrator) while Gestu is not. Windows UIPI blocks mouse/keyboard input to elevated windows; ask the user or run Gestu as Administrator.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Window {
    pub id: String,
    raw: usize,
    pub pid: u32,
    thread: u32,
    class: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Bounds {
    pub rect: [i32; 4],
    pub dpi: u32,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MonitorRect {
    pub index: usize,
    pub primary: bool,
    pub rect: [i32; 4],
    pub work_rect: [i32; 4],
}
struct Snapshot {
    id: String,
    controls: Vec<Value>,
    depth: usize,
    limit: usize,
    filter_sig: String,
    truncated: bool,
}
struct Entry {
    owner: String,
    window: Window,
    seen: Instant,
    snapshot: Option<Snapshot>,
}
static WINDOWS: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());

fn owner(ctx: &ToolContext) -> String {
    let conversation = ctx.conversation_id.clone().unwrap_or_else(control::owner);
    format!(
        "{:?}:{:?}:{:?}:{:?}",
        ctx.data_dir, conversation, ctx.subagent_mode, ctx.browser_profile
    )
}
fn token() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..16].to_string()
}

pub(crate) fn uipi_blocked_error() -> String {
    UIPI_ERROR_MSG.to_string()
}

pub(crate) fn current_process_elevated() -> bool {
    static CACHED: OnceLock<bool> = OnceLock::new();
    *CACHED.get_or_init(|| unsafe {
        let mut tok = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).is_err() {
            return false;
        }
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            tok,
            TokenElevation,
            Some((&mut elev as *mut TOKEN_ELEVATION).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .is_ok();
        let _ = CloseHandle(tok);
        ok && elev.TokenIsElevated != 0
    })
}

pub(crate) fn is_pid_elevated(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    if pid == std::process::id() {
        return current_process_elevated();
    }
    unsafe {
        match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Err(e) => {
                // ERROR_ACCESS_DENIED (0x80070005) on OpenProcess indicates an elevated or
                // protected process that our non-elevated token cannot inspect.
                e.code().0 as u32 == 0x80070005 || GetLastError() == ERROR_ACCESS_DENIED
            }
            Ok(proc_handle) => {
                let mut tok = HANDLE::default();
                let elevated = match OpenProcessToken(proc_handle, TOKEN_QUERY, &mut tok) {
                    Err(e) => {
                        e.code().0 as u32 == 0x80070005 || GetLastError() == ERROR_ACCESS_DENIED
                    }
                    Ok(()) => {
                        let mut elev = TOKEN_ELEVATION::default();
                        let mut ret_len = 0u32;
                        let ok = GetTokenInformation(
                            tok,
                            TokenElevation,
                            Some((&mut elev as *mut TOKEN_ELEVATION).cast()),
                            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                            &mut ret_len,
                        )
                        .is_ok();
                        let _ = CloseHandle(tok);
                        ok && elev.TokenIsElevated != 0
                    }
                };
                let _ = CloseHandle(proc_handle);
                elevated
            }
        }
    }
}

pub(crate) fn is_window_elevated(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    is_pid_elevated(pid)
}

pub(crate) fn diagnose_input_error(hwnd: HWND, err: String) -> String {
    if !current_process_elevated() {
        if !hwnd.0.is_null() && is_window_elevated(hwnd) {
            return uipi_blocked_error();
        }
        let lower = err.to_ascii_lowercase();
        if lower.contains("0x80070003")
            || lower.contains("0x80070005")
            || lower.contains("access is denied")
            || lower.contains("access_denied")
        {
            let fg = unsafe { GetForegroundWindow() };
            if !fg.0.is_null() && is_window_elevated(fg) {
                return uipi_blocked_error();
            }
        }
    }
    err
}

pub(crate) fn process_path_for_pid(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if ok && len > 0 {
            Some(String::from_utf16_lossy(&buf[..len as usize]))
        } else {
            None
        }
    }
}

pub(crate) fn process_name_for_pid(pid: u32) -> Option<String> {
    let full = process_path_for_pid(pid)?;
    Path::new(&full)
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::to_owned)
}

pub(crate) fn window_title(hwnd: HWND) -> String {
    if hwnd.0.is_null() {
        return String::new();
    }
    unsafe {
        let mut buf = [0u16; 512];
        let len = GetWindowTextW(hwnd, &mut buf);
        if len > 0 {
            String::from_utf16_lossy(&buf[..len as usize])
        } else {
            String::new()
        }
    }
}

pub(crate) fn is_window_cloaked(hwnd: HWND) -> bool {
    unsafe {
        let mut cloaked: u32 = 0;
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
    }
}

pub(crate) fn window_rect(hwnd: HWND) -> [i32; 4] {
    unsafe {
        let mut r = RECT::default();
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut r as *mut RECT).cast(),
            std::mem::size_of::<RECT>() as u32,
        )
        .is_err()
        {
            let _ = GetWindowRect(hwnd, &mut r);
        }
        [r.left, r.top, r.right - r.left, r.bottom - r.top]
    }
}

pub(crate) fn pid_for_hwnd(hwnd: HWND) -> u32 {
    if hwnd.0.is_null() {
        return 0;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PidWindowSummary {
    pub hwnd_u64: u64,
    pub window_id: String,
    pub title: String,
    pub process_name: String,
    pub rect: [i32; 4],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PidWindowDiff {
    pub new_windows: Vec<PidWindowSummary>,
    pub target_closed: bool,
    pub fallback_window: Option<PidWindowSummary>,
}

/// Fast (~0.5ms) `EnumWindows` snapshot of visible top-level windows/dialogs/popups belonging
/// to `pid`, preserving Z-order (frontmost first) while filtering out tooltips, shadows, and
/// click-through/1x1 helper windows.
pub(crate) fn snapshot_pid_windows(pid: u32) -> Vec<PidWindowSummary> {
    if pid == 0 {
        return Vec::new();
    }
    struct RawPidScan {
        pid: u32,
        hwnds: Vec<HWND>,
    }
    unsafe extern "system" fn enum_pid_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        unsafe {
            let state = &mut *(lparam.0 as *mut RawPidScan);
            let mut win_pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut win_pid));
            if win_pid == state.pid {
                state.hwnds.push(hwnd);
            }
            BOOL(1)
        }
    }

    let mut scan = RawPidScan {
        pid,
        hwnds: Vec::with_capacity(8),
    };
    unsafe {
        let _ = EnumWindows(
            Some(enum_pid_proc),
            LPARAM((&mut scan as *mut RawPidScan) as isize),
        );
    }
    if scan.hwnds.is_empty() {
        return Vec::new();
    }

    let process_name = process_name_for_pid(pid).unwrap_or_default();
    let self_pid = std::process::id();
    let mut out = Vec::with_capacity(scan.hwnds.len());

    for hwnd in scan.hwnds {
        unsafe {
            if !IsWindow(Some(hwnd)).as_bool()
                || !IsWindowVisible(hwnd).as_bool()
                || IsIconic(hwnd).as_bool()
                || is_window_cloaked(hwnd)
            {
                continue;
            }
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            if (style & WS_CHILD.0) != 0 {
                continue;
            }
            let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            if pid == self_pid && is_noactivate_overlay_style(ex_style) {
                continue;
            }
            if (ex_style & WS_EX_TRANSPARENT.0) != 0 && (ex_style & WS_EX_LAYERED.0) != 0 {
                continue;
            }

            let mut class_buf = [0u16; 256];
            let class_len = GetClassNameW(hwnd, &mut class_buf).max(0) as usize;
            if class_len == 0 {
                continue;
            }
            let class_lower =
                String::from_utf16_lossy(&class_buf[..class_len]).to_ascii_lowercase();
            if class_lower.contains("tooltip")
                || class_lower.contains("shadow")
                || class_lower.starts_with("ole")
                || class_lower.starts_with("cic")
                || matches!(
                    class_lower.as_str(),
                    "ime"
                        | "msctfime ui"
                        | "dummydwmlistenerwindow"
                        | "gdi+ hook window class"
                        | "progman"
                        | "workerw"
                        | "shell_traywnd"
                        | "shell_secondarytraywnd"
                )
            {
                continue;
            }

            let rect = window_rect(hwnd);
            if rect[2] < 24 || rect[3] < 18 {
                continue;
            }

            let title = window_title(hwnd);
            let title_trimmed = title.trim();
            if title_trimmed.is_empty() {
                // Keep real interactive popup menus (Win32 #32768, Qt QMenu popups) while
                // skipping anonymous/non-activating helper surfaces.
                let is_popup_menu = class_lower == "#32768"
                    || class_lower.contains("popup")
                    || class_lower.contains("menu");
                if !is_popup_menu
                    || (ex_style & (WS_EX_NOACTIVATE.0 | WS_EX_TRANSPARENT.0)) != 0
                    || rect[2] < 40
                    || rect[3] < 24
                {
                    continue;
                }
            }

            out.push(PidWindowSummary {
                hwnd_u64: hwnd.0 as usize as u64,
                window_id: String::new(),
                title,
                process_name: process_name.clone(),
                rect,
            });
        }
    }
    out
}

/// Computes newly opened windows/dialogs and target-window closure (+ parent fallback)
/// between two `snapshot_pid_windows` captures for the same PID.
pub(crate) fn diff_pid_windows(
    before: &[PidWindowSummary],
    after: &[PidWindowSummary],
    target_hwnd_u64: u64,
) -> PidWindowDiff {
    let before_ids: HashSet<u64> = before.iter().map(|w| w.hwnd_u64).collect();
    let new_windows: Vec<PidWindowSummary> = after
        .iter()
        .filter(|w| !before_ids.contains(&w.hwnd_u64))
        .cloned()
        .collect();

    let target_closed = target_hwnd_u64 != 0
        && before_ids.contains(&target_hwnd_u64)
        && !after.iter().any(|w| w.hwnd_u64 == target_hwnd_u64);

    let fallback_window = if target_closed {
        after
            .iter()
            .find(|w| !w.title.trim().is_empty())
            .or_else(|| after.first())
            .cloned()
    } else {
        None
    };

    PidWindowDiff {
        new_windows,
        target_closed,
        fallback_window,
    }
}

fn resolve_summary_window_id(summary: &PidWindowSummary, ctx: &ToolContext) -> String {
    if !summary.window_id.is_empty() {
        return summary.window_id.clone();
    }
    if summary.hwnd_u64 != 0
        && let Ok(reg) = register_hwnd(HWND(summary.hwnd_u64 as usize as *mut _), ctx)
    {
        return reg.id;
    }
    String::new()
}

/// Attaches `new_windows`, `window_closed`, and `parent_window` fields to a desktop tool JSON
/// result when `diff` detected a new dialog/popup or closed target window.
pub(crate) fn attach_pid_window_diff(out: &mut Value, diff: &PidWindowDiff, ctx: &ToolContext) {
    if !diff.new_windows.is_empty() {
        let mut arr = Vec::with_capacity(diff.new_windows.len());
        for w in &diff.new_windows {
            let wid = resolve_summary_window_id(w, ctx);
            arr.push(json!({
                "window_id": wid,
                "title": w.title,
                "process_name": w.process_name,
                "rect": w.rect,
            }));
        }
        out["new_windows"] = json!(arr);
    }
    if diff.target_closed {
        out["window_closed"] = json!(true);
        if let Some(fb) = &diff.fallback_window {
            let wid = resolve_summary_window_id(fb, ctx);
            out["parent_window"] = json!({
                "window_id": wid,
                "title": fb.title,
                "process_name": fb.process_name,
                "rect": fb.rect,
            });
        }
    }
}

pub(crate) fn window_state(hwnd: HWND) -> &'static str {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            "hidden_tray"
        } else if is_window_cloaked(hwnd) {
            "cloaked"
        } else if IsIconic(hwnd).as_bool() {
            "minimized"
        } else if IsZoomed(hwnd).as_bool() {
            "maximized"
        } else {
            "visible"
        }
    }
}

pub(crate) fn list_monitors() -> Vec<MonitorRect> {
    unsafe extern "system" fn mon_proc(
        hmon: HMONITOR,
        _hdc: HDC,
        _rc: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        unsafe {
            let list = &mut *(lparam.0 as *mut Vec<MonitorRect>);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(hmon, &mut info).as_bool() {
                let r = info.rcMonitor;
                let w = info.rcWork;
                list.push(MonitorRect {
                    index: 0,
                    primary: (info.dwFlags & MONITORINFOF_PRIMARY) != 0,
                    rect: [r.left, r.top, r.right - r.left, r.bottom - r.top],
                    work_rect: [w.left, w.top, w.right - w.left, w.bottom - w.top],
                });
            }
            BOOL(1)
        }
    }
    let mut monitors: Vec<MonitorRect> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(mon_proc),
            LPARAM((&mut monitors as *mut Vec<MonitorRect>) as isize),
        );
    }
    monitors.sort_by_key(|m| (!m.primary, m.rect[0], m.rect[1]));
    for (i, m) in monitors.iter_mut().enumerate() {
        m.index = i;
    }
    monitors
}

pub(crate) fn monitor_index_for_rect(monitors: &[MonitorRect], rect: [i32; 4]) -> usize {
    if monitors.is_empty() {
        return 0;
    }
    let [x, y, w, h] = rect;
    if w <= 0 || h <= 0 {
        return 0;
    }
    let r = x + w;
    let b = y + h;
    let mut best_idx = 0usize;
    let mut best_area = -1i64;
    for m in monitors {
        let [mx, my, mw, mh] = m.rect;
        let ix = (r.min(mx + mw) - x.max(mx)).max(0) as i64;
        let iy = (b.min(my + mh) - y.max(my)).max(0) as i64;
        let area = ix * iy;
        if area > best_area {
            best_area = area;
            best_idx = m.index;
        }
    }
    if best_area > 0 {
        return best_idx;
    }
    let cx = x as i64 + w as i64 / 2;
    let cy = y as i64 + h as i64 / 2;
    monitors
        .iter()
        .min_by_key(|m| {
            let mcx = m.rect[0] as i64 + m.rect[2] as i64 / 2;
            let mcy = m.rect[1] as i64 + m.rect[3] as i64 / 2;
            (cx - mcx).abs() + (cy - mcy).abs()
        })
        .map(|m| m.index)
        .unwrap_or(0)
}

pub(crate) fn monitor_work_area(hwnd: HWND, monitor_index: Option<usize>) -> [i32; 4] {
    if let Some(idx) = monitor_index {
        let monitors = list_monitors();
        if let Some(m) = monitors.get(idx) {
            return m.work_rect;
        }
    }
    unsafe {
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !hmon.0.is_null() && GetMonitorInfoW(hmon, &mut info).as_bool() {
            let w = info.rcWork;
            return [w.left, w.top, w.right - w.left, w.bottom - w.top];
        }
        [
            0,
            0,
            GetSystemMetrics(SM_CXSCREEN),
            GetSystemMetrics(SM_CYSCREEN),
        ]
    }
}

pub(crate) fn compute_snap_rect(
    work: [i32; 4],
    current: [i32; 4],
    snap: &str,
) -> Result<[i32; 4], String> {
    let [wx, wy, ww, wh] = work;
    if ww <= 0 || wh <= 0 {
        return Err("Invalid monitor work area".into());
    }
    let half_w = ww / 2;
    let half_h = wh / 2;
    let right_w = ww - half_w;
    let bottom_h = wh - half_h;
    match snap.trim().to_ascii_lowercase().as_str() {
        "left" => Ok([wx, wy, half_w, wh]),
        "right" => Ok([wx + half_w, wy, right_w, wh]),
        "top_left" => Ok([wx, wy, half_w, half_h]),
        "top_right" => Ok([wx + half_w, wy, right_w, half_h]),
        "bottom_left" => Ok([wx, wy + half_h, half_w, bottom_h]),
        "bottom_right" => Ok([wx + half_w, wy + half_h, right_w, bottom_h]),
        "center" => {
            let max_w = ((ww as f64 * 0.85).round() as i32).max(1).min(ww);
            let max_h = ((wh as f64 * 0.85).round() as i32).max(1).min(wh);
            let min_w = 320.min(max_w);
            let min_h = 240.min(max_h);
            let cw = if current[2] > 0 {
                current[2].clamp(min_w, max_w)
            } else {
                (ww * 3 / 4).clamp(min_w, max_w)
            };
            let ch = if current[3] > 0 {
                current[3].clamp(min_h, max_h)
            } else {
                (wh * 3 / 4).clamp(min_h, max_h)
            };
            Ok([wx + (ww - cw) / 2, wy + (wh - ch) / 2, cw, ch])
        }
        other => Err(format!(
            "Unknown snap position '{other}'. Expected left, right, top_left, top_right, bottom_left, bottom_right, or center."
        )),
    }
}

pub(crate) fn is_own_process_window(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid != 0 && pid == std::process::id()
}

pub(crate) fn is_noactivate_overlay_style(ex_style: u32) -> bool {
    (ex_style & WS_EX_NOACTIVATE.0) != 0
}

pub(crate) fn is_own_noactivate_overlay(hwnd: HWND) -> bool {
    if !is_own_process_window(hwnd) {
        return false;
    }
    let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 };
    is_noactivate_overlay_style(ex_style)
}

pub(crate) fn is_valid_visible_window(hwnd: HWND) -> bool {
    unsafe {
        !hwnd.0.is_null()
            && IsWindow(Some(hwnd)).as_bool()
            && IsWindowVisible(hwnd).as_bool()
            && !IsIconic(hwnd).as_bool()
            && !is_window_cloaked(hwnd)
    }
}

/// Returns the root top-level window covering `(x, y)`, transparently looking past any
/// Gestu own-process `WS_EX_NOACTIVATE` overlay windows (such as the voice ticker or edge glow).
pub(crate) fn top_window_at_ignoring_own_overlays((x, y): (i32, i32)) -> HWND {
    unsafe {
        let hit = GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT);
        if hit.0.is_null() || !is_own_noactivate_overlay(hit) {
            return hit;
        }
        let mut cur = GetWindow(hit, GW_HWNDNEXT).unwrap_or_default();
        let mut steps = 0usize;
        while !cur.0.is_null() && steps < 512 {
            steps += 1;
            if IsWindowVisible(cur).as_bool()
                && !IsIconic(cur).as_bool()
                && !is_window_cloaked(cur)
                && !is_own_noactivate_overlay(cur)
            {
                let ex = GetWindowLongW(cur, GWL_EXSTYLE) as u32;
                let click_through = (ex & WS_EX_TRANSPARENT.0) != 0 && (ex & WS_EX_LAYERED.0) != 0;
                if !click_through {
                    let mut r = RECT::default();
                    let has_rect = DwmGetWindowAttribute(
                        cur,
                        DWMWA_EXTENDED_FRAME_BOUNDS,
                        (&mut r as *mut RECT).cast(),
                        std::mem::size_of::<RECT>() as u32,
                    )
                    .is_ok()
                        || GetWindowRect(cur, &mut r).is_ok();
                    if has_rect && x >= r.left && x < r.right && y >= r.top && y < r.bottom {
                        return cur;
                    }
                }
            }
            cur = GetWindow(cur, GW_HWNDNEXT).unwrap_or_default();
        }
        hit
    }
}

/// Computes non-negative invisible DWM border insets `[left, top, right, bottom]`
/// between `GetWindowRect` (`win_rect`) and `DWMWA_EXTENDED_FRAME_BOUNDS` (`ext_rect`).
pub(crate) fn dwm_frame_insets_from_rects(win_rect: [i32; 4], ext_rect: [i32; 4]) -> [i32; 4] {
    let [wl, wt, ww, wh] = win_rect;
    let [el, et, ew, eh] = ext_rect;
    if ww <= 0 || wh <= 0 || ew <= 0 || eh <= 0 {
        return [0, 0, 0, 0];
    }
    let wr = wl + ww;
    let wb = wt + wh;
    let er = el + ew;
    let eb = et + eh;
    let left = el - wl;
    let top = et - wt;
    let right = wr - er;
    let bottom = wb - eb;
    const MAX_BORDER: i32 = 32;
    if !(0..=MAX_BORDER).contains(&left)
        || !(0..=MAX_BORDER).contains(&top)
        || !(0..=MAX_BORDER).contains(&right)
        || !(0..=MAX_BORDER).contains(&bottom)
    {
        return [0, 0, 0, 0];
    }
    [left, top, right, bottom]
}

/// Expands a desired visible target rect by the window's invisible DWM frame insets so that
/// `SetWindowPos` lands the visible frame flush against monitor work areas and adjacent windows.
pub(crate) fn compensate_dwm_rect(target_visible: [i32; 4], insets: [i32; 4]) -> [i32; 4] {
    let [tx, ty, tw, th] = target_visible;
    let [left, top, right, bottom] = insets;
    [
        tx - left,
        ty - top,
        (tw + left + right).max(1),
        (th + top + bottom).max(1),
    ]
}

fn dwm_frame_insets(hwnd: HWND) -> [i32; 4] {
    unsafe {
        let mut wr = RECT::default();
        let mut er = RECT::default();
        if GetWindowRect(hwnd, &mut wr).is_err() {
            return [0, 0, 0, 0];
        }
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut er as *mut RECT).cast(),
            std::mem::size_of::<RECT>() as u32,
        )
        .is_err()
        {
            return [0, 0, 0, 0];
        }
        dwm_frame_insets_from_rects(
            [wr.left, wr.top, wr.right - wr.left, wr.bottom - wr.top],
            [er.left, er.top, er.right - er.left, er.bottom - er.top],
        )
    }
}

pub(crate) fn has_meaningful_window_rect(rect: [i32; 4]) -> bool {
    rect[2] >= 64 && rect[3] >= 40
}

fn rect_intersects_any_monitor(rect: [i32; 4], monitors: &[MonitorRect]) -> bool {
    let [x, y, w, h] = rect;
    if w <= 0 || h <= 0 {
        return false;
    }
    if monitors.is_empty() {
        return true;
    }
    let r = x + w;
    let b = y + h;
    monitors.iter().any(|m| {
        let [mx, my, mw, mh] = m.rect;
        x < mx + mw && r > mx && y < my + mh && b > my
    })
}

fn verify_revealed_hidden_window(hwnd: HWND) -> Result<(), String> {
    unsafe {
        if hwnd.0.is_null()
            || !IsWindow(Some(hwnd)).as_bool()
            || !IsWindowVisible(hwnd).as_bool()
            || IsIconic(hwnd).as_bool()
            || is_window_cloaked(hwnd)
        {
            return Err(
                "Hidden tray window did not become visible after restore. Call desktop_list_windows(include_hidden_tray=true) to inspect tray_icons and click its system-tray icon."
                    .into(),
            );
        }
        let rect = window_rect(hwnd);
        let monitors = list_monitors();
        let mut client = RECT::default();
        let client_ok = GetClientRect(hwnd, &mut client).is_ok()
            && (client.right - client.left) > 0
            && (client.bottom - client.top) > 0;
        if !has_meaningful_window_rect(rect)
            || !rect_intersects_any_monitor(rect, &monitors)
            || !client_ok
        {
            return Err(
                "Raw ShowWindow only exposed an empty or off-screen frame for this tray app. Call desktop_list_windows(include_hidden_tray=true) to inspect tray_icons and click its system-tray icon directly."
                    .into(),
            );
        }
        Ok(())
    }
}

impl Window {
    pub fn handle(&self) -> HWND {
        HWND(self.raw as *mut _)
    }

    pub fn hwnd_u64(&self) -> u64 {
        self.raw as u64
    }
    pub(crate) fn identify_any(hwnd: HWND, id: String) -> Result<Self, String> {
        unsafe {
            if hwnd.0.is_null() || !IsWindow(Some(hwnd)).as_bool() {
                return Err("Window no longer exists. List windows again.".into());
            }
            let mut pid = 0;
            let thread = GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let mut buf = [0u16; 256];
            let len = GetClassNameW(hwnd, &mut buf);
            if thread == 0 || pid == 0 || len <= 0 {
                return Err("Window unavailable. List windows again.".into());
            }
            Ok(Self {
                id,
                raw: hwnd.0 as usize,
                pid,
                thread,
                class: String::from_utf16_lossy(&buf[..len as usize]),
            })
        }
    }
    fn identify(hwnd: HWND, id: String) -> Result<Self, String> {
        let win = Self::identify_any(hwnd, id)?;
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                return Err(
                    "Window unavailable or minimized. Restore it with desktop_window(action='restore') and inspect again."
                        .into(),
                );
            }
        }
        Ok(win)
    }
    pub(crate) fn check_exists(&self) -> Result<(), String> {
        if Self::identify_any(self.handle(), self.id.clone())? != *self {
            return Err("Window closed or replaced. List windows again.".into());
        }
        Ok(())
    }
    pub fn check(&self) -> Result<(), String> {
        if Self::identify(self.handle(), self.id.clone())? != *self {
            return Err("Window replaced. Inspect again.".into());
        }
        Ok(())
    }
    pub(crate) fn is_visible_and_restored(&self) -> bool {
        unsafe {
            let h = self.handle();
            !h.0.is_null()
                && IsWindow(Some(h)).as_bool()
                && IsWindowVisible(h).as_bool()
                && !IsIconic(h).as_bool()
        }
    }
    pub fn contains(&self, (x, y): (i32, i32)) -> bool {
        top_window_at_ignoring_own_overlays((x, y)) == self.handle()
    }
    pub fn bounds(&self) -> Result<Bounds, String> {
        self.check()?;
        unsafe {
            let mut r = RECT::default();
            let h = self.handle();
            if DwmGetWindowAttribute(
                h,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&mut r as *mut RECT).cast(),
                std::mem::size_of::<RECT>() as u32,
            )
            .is_err()
            {
                GetWindowRect(h, &mut r).map_err(|e| e.to_string())?;
            }
            let rect = [r.left, r.top, r.right - r.left, r.bottom - r.top];
            let dpi = GetDpiForWindow(h);
            if rect[2] <= 0 || rect[3] <= 0 || dpi == 0 {
                return Err("Invalid window bounds".into());
            }
            Ok(Bounds { rect, dpi })
        }
    }
}

pub(crate) fn register_hwnd(hwnd: HWND, ctx: &ToolContext) -> Result<Window, String> {
    crate::elevated_broker::set_default_data_dir(&ctx.data_dir);
    let owner = owner(ctx);
    let identified = Window::identify_any(hwnd, token())?;
    let mut entries = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    entries.retain(|e| e.seen.elapsed() < Duration::from_secs(1200));
    if let Some(i) = entries.iter().position(|e| {
        e.owner == owner
            && e.window.raw == identified.raw
            && e.window.pid == identified.pid
            && e.window.thread == identified.thread
            && e.window.class == identified.class
    }) {
        let mut e = entries.remove(i).unwrap();
        e.seen = Instant::now();
        let win = e.window.clone();
        entries.push_back(e);
        return Ok(win);
    }
    if entries.len() >= WINDOW_CACHE_LIMIT {
        entries.pop_front();
    }
    entries.push_back(Entry {
        owner,
        window: identified.clone(),
        seen: Instant::now(),
        snapshot: None,
    });
    Ok(identified)
}

fn is_ignored_system_process(proc_lower: &str) -> bool {
    matches!(
        proc_lower,
        "" | "svchost.exe"
            | "dwm.exe"
            | "csrss.exe"
            | "winlogon.exe"
            | "wininit.exe"
            | "services.exe"
            | "lsass.exe"
            | "smss.exe"
            | "fontdrvhost.exe"
            | "sihost.exe"
            | "ctfmon.exe"
            | "runtimebroker.exe"
            | "dllhost.exe"
            | "conhost.exe"
            | "taskhostw.exe"
            | "searchhost.exe"
            | "searchindexer.exe"
            | "startmenuexperiencehost.exe"
            | "shellexperiencehost.exe"
            | "textinputhost.exe"
            | "lockapp.exe"
            | "applicationframehost.exe"
            | "systemsettingsbroker.exe"
            | "securityhealthsystray.exe"
            | "widgets.exe"
            | "widgetservice.exe"
            | "phoneexperiencehost.exe"
            | "explorer.exe"
            | "audiodg.exe"
            | "spoolsv.exe"
            | "wmiprvse.exe"
            | "backgroundtaskhost.exe"
            | "smartscreen.exe"
            | "msedgewebview2.exe"
            | "wudfhost.exe"
            | "dashost.exe"
            | "sihost64.exe"
    )
}

fn is_ignored_hidden_class(class_name: &str) -> bool {
    let lower = class_name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "ime"
            | "msctfime ui"
            | "gdi+ hook window class"
            | "olemainthreadwndclass"
            | "cicmarshalwndclass"
            | "cicloaderwndclass"
            | "workerw"
            | "progman"
            | "shell_traywnd"
            | "shell_secondarytraywnd"
            | "edgeuiinputtopwndclass"
            | "dummydwmlistenerwindow"
            | "tooltip"
            | "tooltips_class32"
            | "auto-suggest dropdown"
            | "combolbox"
            | "#32768"
            | "foregroundstaging"
            | "applicationmanager_desktopshellwindow"
            | "xaml_windowedpopupclass"
            | "static"
            | "edit"
            | "button"
            | "combobox"
            | "listbox"
            | "scrollbar"
            | "ms_webcheckmonitor"
            | "dde server window"
            | "mediacontextnotificationwindow"
            | "systemresourcenotifywindow"
            | "hiddenfaxwindow"
            | "broadcastlistenerwindow"
            | "diemwin"
            | "taskhostwindow"
            | "nativehwndhost"
            | "vguipopupwindow"
    ) || lower.starts_with("ole")
        || lower.starts_with("cic")
        || lower.contains("message")
        || lower.contains("tooltip")
}

#[derive(Clone, Debug)]
struct EnumeratedWindow {
    hwnd_raw: usize,
    title: String,
    process_name: String,
    pid: u32,
    state: &'static str,
    covered: bool,
    elevated: bool,
    rect: [i32; 4],
    monitor_index: usize,
    z_rank: usize,
}
impl EnumeratedWindow {
    fn hwnd(&self) -> HWND {
        HWND(self.hwnd_raw as *mut _)
    }
}

pub(crate) fn parse_window_query_terms(query: Option<&str>) -> Vec<String> {
    query
        .map(|raw| {
            raw.split(['|', ','])
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase)
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn matches_window_query(title: &str, process_name: &str, terms: &[String]) -> bool {
    if terms.is_empty() {
        return true;
    }
    let title_lower = title.to_ascii_lowercase();
    let proc_lower = process_name.to_ascii_lowercase();
    let stem = proc_lower.strip_suffix(".exe").unwrap_or(&proc_lower);
    terms
        .iter()
        .any(|q| title_lower.contains(q) || proc_lower.contains(q) || stem.contains(q))
}

fn enumerate_windows_raw(
    query: Option<&str>,
    include_minimized: bool,
    include_hidden_tray: bool,
) -> (Vec<EnumeratedWindow>, Vec<MonitorRect>) {
    let monitors = list_monitors();
    let fg = unsafe { GetForegroundWindow() };
    let self_pid = std::process::id();

    struct RawHwnd {
        hwnd: HWND,
        z_rank: usize,
    }
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        unsafe {
            let list = &mut *(lparam.0 as *mut Vec<RawHwnd>);
            let z_rank = list.len();
            list.push(RawHwnd { hwnd, z_rank });
            BOOL(1)
        }
    }
    let mut raw: Vec<RawHwnd> = Vec::with_capacity(256);
    unsafe {
        let _ = EnumWindows(
            Some(enum_proc),
            LPARAM((&mut raw as *mut Vec<RawHwnd>) as isize),
        );
    }

    let mut proc_cache: HashMap<u32, String> = HashMap::new();
    let mut elev_cache: HashMap<u32, bool> = HashMap::new();
    let mut normal: Vec<EnumeratedWindow> = Vec::new();
    let mut normal_pids: HashSet<u32> = HashSet::new();
    let mut hidden_by_pid: HashMap<u32, (i64, EnumeratedWindow)> = HashMap::new();
    let query_terms = parse_window_query_terms(query);

    for item in raw {
        let hwnd = item.hwnd;
        unsafe {
            if !IsWindow(Some(hwnd)).as_bool() {
                continue;
            }
            let mut pid = 0u32;
            let tid = GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if tid == 0 || pid == 0 {
                continue;
            }
            let visible = IsWindowVisible(hwnd).as_bool();
            if !visible && !include_hidden_tray {
                continue;
            }

            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            if (style & WS_CHILD.0) != 0 {
                continue;
            }
            let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            let owner_hwnd = GetWindow(hwnd, GW_OWNER).unwrap_or_default();

            let mut class_buf = [0u16; 256];
            let class_len = GetClassNameW(hwnd, &mut class_buf).max(0) as usize;
            if class_len == 0 {
                continue;
            }
            let class_name = String::from_utf16_lossy(&class_buf[..class_len]);
            let title = window_title(hwnd);
            let title_trimmed = title.trim();

            let process_name = proc_cache
                .entry(pid)
                .or_insert_with(|| process_name_for_pid(pid).unwrap_or_default())
                .clone();

            if visible {
                if title_trimmed.is_empty() {
                    continue;
                }
                if matches!(
                    class_name.as_str(),
                    "Progman"
                        | "WorkerW"
                        | "Shell_TrayWnd"
                        | "Shell_SecondaryTrayWnd"
                        | "Windows.UI.Core.CoreWindow"
                ) {
                    continue;
                }
                if pid == self_pid && is_noactivate_overlay_style(ex_style) {
                    continue;
                }
                if (ex_style & WS_EX_TOOLWINDOW.0) != 0 && !owner_hwnd.0.is_null() {
                    continue;
                }
                let cloaked = is_window_cloaked(hwnd);
                let iconic = IsIconic(hwnd).as_bool();
                let zoomed = IsZoomed(hwnd).as_bool();
                if iconic && !include_minimized {
                    continue;
                }
                if cloaked && !include_minimized {
                    continue;
                }
                let state = if cloaked {
                    "cloaked"
                } else if iconic {
                    "minimized"
                } else if zoomed {
                    "maximized"
                } else {
                    "visible"
                };
                let rect = window_rect(hwnd);
                if !iconic && (rect[2] <= 0 || rect[3] <= 0) {
                    continue;
                }
                normal_pids.insert(pid);
                if !matches_window_query(&title, &process_name, &query_terms) {
                    continue;
                }
                let covered = if state == "minimized" || state == "cloaked" {
                    true
                } else if hwnd == fg {
                    false
                } else {
                    let cx = rect[0] + rect[2] / 2;
                    let cy = rect[1] + rect[3] / 2;
                    top_window_at_ignoring_own_overlays((cx, cy)) != hwnd
                };
                let elevated = *elev_cache
                    .entry(pid)
                    .or_insert_with(|| is_pid_elevated(pid));
                let monitor_index = monitor_index_for_rect(&monitors, rect);
                normal.push(EnumeratedWindow {
                    hwnd_raw: hwnd.0 as usize,
                    title,
                    process_name,
                    pid,
                    state,
                    covered,
                    elevated,
                    rect,
                    monitor_index,
                    z_rank: item.z_rank,
                });
            } else {
                // Hidden tray app candidate
                if pid == self_pid || !owner_hwnd.0.is_null() {
                    continue;
                }
                let proc_lower = process_name.to_ascii_lowercase();
                if is_ignored_system_process(&proc_lower) || is_ignored_hidden_class(&class_name) {
                    continue;
                }
                let rect = window_rect(hwnd);
                let has_window_chrome =
                    (style & (WS_CAPTION.0 | WS_THICKFRAME.0 | WS_SYSMENU.0)) != 0;
                let area = i64::from(rect[2].max(0)) * i64::from(rect[3].max(0));
                let looks_like_app_window = if !title_trimmed.is_empty() {
                    has_window_chrome || (rect[2] >= 100 && rect[3] >= 60)
                } else {
                    has_window_chrome && rect[2] >= 150 && rect[3] >= 100
                };
                if !looks_like_app_window {
                    continue;
                }
                if !matches_window_query(&title, &process_name, &query_terms) {
                    continue;
                }
                let elevated = *elev_cache
                    .entry(pid)
                    .or_insert_with(|| is_pid_elevated(pid));
                let monitor_index = monitor_index_for_rect(&monitors, rect);
                let score = (if !title_trimmed.is_empty() {
                    1_000_000_000
                } else {
                    0
                }) + (if has_window_chrome { 100_000_000 } else { 0 })
                    + area.min(50_000_000);
                let candidate = EnumeratedWindow {
                    hwnd_raw: hwnd.0 as usize,
                    title: if title_trimmed.is_empty() {
                        process_name
                            .strip_suffix(".exe")
                            .or_else(|| process_name.strip_suffix(".EXE"))
                            .unwrap_or(&process_name)
                            .to_string()
                    } else {
                        title
                    },
                    process_name,
                    pid,
                    state: "hidden_tray",
                    covered: true,
                    elevated,
                    rect,
                    monitor_index,
                    z_rank: item.z_rank,
                };
                match hidden_by_pid.get(&pid) {
                    Some((best_score, _)) if *best_score >= score => {}
                    _ => {
                        hidden_by_pid.insert(pid, (score, candidate));
                    }
                }
            }
        }
    }

    for (pid, (_, hidden)) in hidden_by_pid {
        if !normal_pids.contains(&pid) {
            normal.push(hidden);
        }
    }

    normal.sort_by_key(|w| {
        let bucket = match w.state {
            "visible" | "maximized" => 0,
            "minimized" => 1,
            "cloaked" => 2,
            _ => 3,
        };
        (bucket, w.z_rank)
    });

    (normal, monitors)
}

pub(crate) fn classify_tray_control(
    name: &str,
    auto_id: &str,
    class_name: &str,
    control_type: &str,
    in_tray_container: bool,
    from_overflow: bool,
) -> Option<&'static str> {
    if !matches!(control_type, "Button" | "MenuItem" | "ListItem") {
        return None;
    }
    let name_trimmed = name.trim();
    let name_lower = name_trimmed.to_ascii_lowercase();
    let id_lower = auto_id.trim().to_ascii_lowercase();
    let class_lower = class_name.trim().to_ascii_lowercase();

    if from_overflow {
        return (!name_trimmed.is_empty()).then_some("overflow");
    }

    // Exclude standard taskbar app launcher/switcher buttons on Shell_TrayWnd.
    if id_lower.starts_with("appid:")
        || matches!(
            id_lower.as_str(),
            "startbutton"
                | "searchbutton"
                | "taskviewbutton"
                | "widgetsbutton"
                | "chatbutton"
                | "copilotbutton"
                | "showdesktopbutton"
        )
    {
        return None;
    }

    if name_lower.contains("show hidden icons")
        || name_lower.contains("notification chevron")
        || id_lower.contains("chevron")
        || id_lower.contains("showhiddenicons")
        || (in_tray_container && id_lower == "1502")
    {
        return Some("overflow_chevron");
    }

    if name_trimmed.is_empty() {
        return None;
    }

    if in_tray_container
        || id_lower.starts_with("notifyitemicon")
        || id_lower == "systemtrayicon"
        || id_lower.starts_with("systemtray")
        || class_lower.contains("systemtray")
    {
        return Some("taskbar");
    }

    None
}

fn is_tray_container_element(name: &str, auto_id: &str, class_name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    let i = auto_id.to_ascii_lowercase();
    let c = class_name.to_ascii_lowercase();
    n.contains("notification area")
        || n.contains("system tray")
        || n.contains("overflow")
        || i.contains("systemtray")
        || i.contains("notify")
        || c.contains("traynotify")
        || c.contains("systemtray")
}

fn build_tray_cache_request(
    automation: &IUIAutomation,
) -> Result<IUIAutomationCacheRequest, String> {
    unsafe {
        let req = automation
            .CreateCacheRequest()
            .map_err(|e| format!("CreateCacheRequest failed: {e}"))?;
        for prop in [
            UIA_NamePropertyId,
            UIA_AutomationIdPropertyId,
            UIA_ClassNamePropertyId,
            UIA_ControlTypePropertyId,
            UIA_BoundingRectanglePropertyId,
            UIA_IsEnabledPropertyId,
            UIA_IsOffscreenPropertyId,
        ] {
            let _ = req.AddProperty(prop);
        }
        let _ = req.SetTreeScope(TreeScope_Element);
        Ok(req)
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn collect_tray_icons_from_hwnd(
    automation: &IUIAutomation,
    cache_req: &IUIAutomationCacheRequest,
    hwnd: HWND,
    from_overflow: bool,
    start_in_tray: bool,
    max_depth: usize,
    max_visited: usize,
    out: &mut Vec<Value>,
    seen: &mut HashSet<(String, i32, i32)>,
) {
    let Ok(root) = (unsafe { automation.ElementFromHandleBuildCache(hwnd, cache_req) }) else {
        return;
    };
    let Ok(walker) = (unsafe { automation.ControlViewWalker() }) else {
        return;
    };
    let mut queue: VecDeque<(IUIAutomationElement, usize, bool)> = VecDeque::new();
    queue.push_back((root, 0, start_in_tray));
    let mut visited = 0usize;

    while let Some((el, depth, in_tray)) = queue.pop_front() {
        visited += 1;
        if visited > max_visited || out.len() >= 64 {
            break;
        }
        let name = unsafe { el.CachedName() }
            .map(|b| b.to_string())
            .unwrap_or_default();
        let auto_id = unsafe { el.CachedAutomationId() }
            .map(|b| b.to_string())
            .unwrap_or_default();
        let class_name = unsafe { el.CachedClassName() }
            .map(|b| b.to_string())
            .unwrap_or_default();
        let ct = unsafe { el.CachedControlType() }
            .map(control_type_name)
            .unwrap_or("Control");
        let enabled = unsafe { el.CachedIsEnabled() }.map_or(true, |b| b.as_bool());
        let offscreen = unsafe { el.CachedIsOffscreen() }.is_ok_and(|b| b.as_bool());
        let rect = unsafe { el.CachedBoundingRectangle() }.unwrap_or_default();
        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;

        let next_in_tray = in_tray || is_tray_container_element(&name, &auto_id, &class_name);

        if depth > 0
            && enabled
            && !offscreen
            && w > 0
            && h > 0
            && let Some(location) =
                classify_tray_control(&name, &auto_id, &class_name, ct, in_tray, from_overflow)
        {
            let click_x = rect.left + w / 2;
            let click_y = rect.top + h / 2;
            let display_name = if name.trim().is_empty() && location == "overflow_chevron" {
                "Show Hidden Icons".to_string()
            } else {
                name.trim().chars().take(120).collect::<String>()
            };
            let dedup_key = (display_name.to_ascii_lowercase(), click_x / 4, click_y / 4);
            if seen.insert(dedup_key) {
                let mut item = json!({
                    "name": display_name,
                    "location": location,
                    "click_x": click_x,
                    "click_y": click_y,
                    "rect": [rect.left, rect.top, w, h],
                });
                if !auto_id.is_empty() {
                    item["automation_id"] = json!(auto_id);
                }
                if location == "overflow_chevron" {
                    item["is_overflow_button"] = json!(true);
                }
                out.push(item);
            }
        }

        if depth >= max_depth {
            continue;
        }
        if let Ok(mut child) = unsafe { walker.GetFirstChildElementBuildCache(&el, cache_req) } {
            loop {
                queue.push_back((child.clone(), depth + 1, next_in_tray));
                match unsafe { walker.GetNextSiblingElementBuildCache(&child, cache_req) } {
                    Ok(next) => child = next,
                    Err(_) => break,
                }
            }
        }
    }
}

fn discover_tray_icons(query: Option<&str>) -> Vec<Value> {
    unsafe {
        let did_init = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let icons = (|| -> Vec<Value> {
            let Ok(automation) =
                CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
            else {
                return Vec::new();
            };
            let Ok(cache_req) = build_tray_cache_request(&automation) else {
                return Vec::new();
            };

            let mut out = Vec::new();
            let mut seen = HashSet::new();

            if let Ok(tray_hwnd) = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null())
                && !tray_hwnd.0.is_null()
                && IsWindowVisible(tray_hwnd).as_bool()
            {
                if let Ok(notify_hwnd) =
                    FindWindowExW(Some(tray_hwnd), None, w!("TrayNotifyWnd"), PCWSTR::null())
                    && !notify_hwnd.0.is_null()
                {
                    collect_tray_icons_from_hwnd(
                        &automation,
                        &cache_req,
                        notify_hwnd,
                        false,
                        true,
                        8,
                        250,
                        &mut out,
                        &mut seen,
                    );
                }
                collect_tray_icons_from_hwnd(
                    &automation,
                    &cache_req,
                    tray_hwnd,
                    false,
                    false,
                    12,
                    600,
                    &mut out,
                    &mut seen,
                );

                // Win10 / ExplorerPatcher fallback: if UIA didn't emit the overflow chevron
                // (e.g. localized label or stripped provider), locate TrayNotifyWnd's child Button HWND.
                let has_chevron = out.iter().any(|item| item["is_overflow_button"] == true);
                if !has_chevron
                    && let Ok(notify_hwnd) =
                        FindWindowExW(Some(tray_hwnd), None, w!("TrayNotifyWnd"), PCWSTR::null())
                    && !notify_hwnd.0.is_null()
                    && let Ok(btn_hwnd) =
                        FindWindowExW(Some(notify_hwnd), None, w!("Button"), PCWSTR::null())
                    && !btn_hwnd.0.is_null()
                    && IsWindowVisible(btn_hwnd).as_bool()
                {
                    let mut r = RECT::default();
                    if GetWindowRect(btn_hwnd, &mut r).is_ok() {
                        let w = r.right - r.left;
                        let h = r.bottom - r.top;
                        if w > 0 && h > 0 {
                            let label = window_title(btn_hwnd);
                            let name = if label.trim().is_empty() {
                                "Show Hidden Icons".to_string()
                            } else {
                                label
                            };
                            out.push(json!({
                                "name": name,
                                "location": "overflow_chevron",
                                "is_overflow_button": true,
                                "click_x": r.left + w / 2,
                                "click_y": r.top + h / 2,
                                "rect": [r.left, r.top, w, h],
                            }));
                        }
                    }
                }
            }

            // Inspect open tray overflow flyout on both Windows 10 (NotifyIconOverflowWindow)
            // and Windows 11 (TopLevelWindowForOverflowXamlIsland).
            for overflow_class in [
                w!("NotifyIconOverflowWindow"),
                w!("TopLevelWindowForOverflowXamlIsland"),
            ] {
                if let Ok(overflow_hwnd) = FindWindowW(overflow_class, PCWSTR::null())
                    && !overflow_hwnd.0.is_null()
                    && IsWindowVisible(overflow_hwnd).as_bool()
                {
                    collect_tray_icons_from_hwnd(
                        &automation,
                        &cache_req,
                        overflow_hwnd,
                        true,
                        true,
                        8,
                        250,
                        &mut out,
                        &mut seen,
                    );
                }
            }

            let query_terms = parse_window_query_terms(query);
            if !query_terms.is_empty() {
                out.retain(|item| {
                    item["is_overflow_button"] == true
                        || item["name"].as_str().is_some_and(|n| {
                            let lower = n.to_ascii_lowercase();
                            query_terms.iter().any(|q| lower.contains(q))
                        })
                });
            }
            out
        })();
        if did_init {
            CoUninitialize();
        }
        icons
    }
}

pub(crate) async fn list_windows(a: &Value, ctx: &ToolContext) -> Result<Value, String> {
    control::check()?;
    let query = a["query"].as_str().map(str::trim).filter(|s| !s.is_empty());
    let include_minimized = a["include_minimized"].as_bool().unwrap_or(true);
    let include_hidden_tray = a["include_hidden_tray"].as_bool().unwrap_or(false);
    let limit = a["limit"].as_u64().unwrap_or(40).clamp(1, 200) as usize;

    let (items, monitors) = enumerate_windows_raw(query, include_minimized, include_hidden_tray);
    let total_matched = items.len();
    let truncated = total_matched > limit;

    let mut windows_out = Vec::with_capacity(items.len().min(limit));
    for item in items.into_iter().take(limit) {
        let Ok(reg) = register_hwnd(item.hwnd(), ctx) else {
            continue;
        };
        windows_out.push(json!({
            "window_id": reg.id,
            "title": item.title,
            "process_name": item.process_name,
            "pid": item.pid,
            "state": item.state,
            "covered": item.covered,
            "elevated": item.elevated,
            "rect": item.rect,
            "monitor_index": item.monitor_index,
        }));
    }

    let monitors_out: Vec<Value> = monitors
        .into_iter()
        .map(|m| {
            json!({
                "index": m.index,
                "primary": m.primary,
                "rect": m.rect,
                "work_rect": m.work_rect,
            })
        })
        .collect();

    let mut out = json!({
        "success": true,
        "count": windows_out.len(),
        "total_matched": total_matched,
        "truncated": truncated,
        "gestu_elevated": current_process_elevated(),
        "windows": windows_out,
        "monitors": monitors_out,
    });

    if include_hidden_tray {
        let query_owned = query.map(str::to_string);
        let tray_icons = tokio::time::timeout(
            Duration::from_secs(2),
            tokio::task::spawn_blocking(move || discover_tray_icons(query_owned.as_deref())),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
        out["tray_icons"] = json!(tray_icons);
    }

    Ok(out)
}

fn find_window_by_selector(
    title: Option<&str>,
    process_name: Option<&str>,
    include_non_visible: bool,
) -> Result<HWND, String> {
    if let Some(t) = title {
        if !include_non_visible {
            return find_window_by_title(t).ok_or_else(|| {
                "Expected one visible window matching the title. Specify a more precise title or use desktop_list_windows.".into()
            });
        }
        let needle = t.to_ascii_lowercase();
        let (list, _) = enumerate_windows_raw(None, true, true);
        let matches: Vec<_> = list
            .into_iter()
            .filter(|w| w.title.to_ascii_lowercase().contains(&needle))
            .collect();
        if matches.len() == 1 {
            return Ok(matches[0].hwnd());
        }
        let exact: Vec<_> = matches
            .iter()
            .filter(|w| w.title.to_ascii_lowercase() == needle)
            .collect();
        if exact.len() == 1 {
            return Ok(exact[0].hwnd());
        }
        if matches.is_empty() {
            return Err(format!(
                "No window matched title '{t}'. Use desktop_list_windows(include_hidden_tray=true) to inspect available windows."
            ));
        }
        let sample: Vec<String> = matches
            .iter()
            .take(5)
            .map(|w| format!("'{}' ({}, {})", w.title, w.process_name, w.state))
            .collect();
        return Err(format!(
            "Multiple windows matched title '{t}': {}. Pass window_id from desktop_list_windows.",
            sample.join(", ")
        ));
    }

    if let Some(proc_q) = process_name {
        let needle = proc_q.trim().to_ascii_lowercase();
        let needle_stem = needle.strip_suffix(".exe").unwrap_or(&needle);
        let (list, _) = enumerate_windows_raw(None, include_non_visible, include_non_visible);
        let matches: Vec<_> = list
            .into_iter()
            .filter(|w| {
                let p = w.process_name.to_ascii_lowercase();
                let stem = p.strip_suffix(".exe").unwrap_or(&p);
                p == needle || stem == needle_stem || p.contains(&needle)
            })
            .collect();
        if matches.is_empty() {
            return Err(format!(
                "No window matched process_name '{proc_q}'. Use desktop_list_windows(include_hidden_tray=true) or desktop_launch_app."
            ));
        }
        // Prefer exact stem/process match and prefer visible/minimized over hidden_tray.
        let exact: Vec<_> = matches
            .iter()
            .filter(|w| {
                let p = w.process_name.to_ascii_lowercase();
                let stem = p.strip_suffix(".exe").unwrap_or(&p);
                p == needle || stem == needle_stem
            })
            .collect();
        let pool = if !exact.is_empty() {
            exact
        } else {
            matches.iter().collect()
        };
        if pool.len() == 1 {
            return Ok(pool[0].hwnd());
        }
        // If multiple windows belong to the same process (e.g. multiple browser windows), pick
        // the topmost Z-order visible/minimized window only if all belong to the same process name;
        // otherwise report ambiguity clearly.
        let distinct_procs: HashSet<String> = pool
            .iter()
            .map(|w| w.process_name.to_ascii_lowercase())
            .collect();
        if distinct_procs.len() == 1 {
            return Ok(pool[0].hwnd());
        }
        let sample: Vec<String> = pool
            .iter()
            .take(5)
            .map(|w| format!("'{}' ({}, {})", w.title, w.process_name, w.state))
            .collect();
        return Err(format!(
            "Multiple processes matched '{proc_q}': {}. Pass window_id from desktop_list_windows.",
            sample.join(", ")
        ));
    }

    Ok(unsafe { GetForegroundWindow() })
}

fn select_impl(a: &Value, ctx: &ToolContext, allow_non_visible: bool) -> Result<Window, String> {
    control::check()?;
    crate::elevated_broker::set_default_data_dir(&ctx.data_dir);
    let owner = owner(ctx);
    let title = a["window_title"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if a.get("window_title").is_some() && title.is_none() {
        return Err("Invalid window title".into());
    }
    let process_name = a["process_name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if a.get("process_name").is_some() && process_name.is_none() {
        return Err("Invalid process_name".into());
    }
    let has_id = a.get("window_id").is_some();
    let selector_count =
        usize::from(has_id) + usize::from(title.is_some()) + usize::from(process_name.is_some());
    if selector_count > 1 {
        return Err("Use only one of window_id, window_title, or process_name".into());
    }

    let hwnd = if has_id {
        None
    } else if title.is_some() || process_name.is_some() {
        Some(find_window_by_selector(
            title,
            process_name,
            allow_non_visible,
        )?)
    } else {
        Some(unsafe { GetForegroundWindow() })
    };

    let mut entries = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    entries.retain(|e| e.seen.elapsed() < Duration::from_secs(1200));
    let w = if let Some(h) = hwnd {
        Some(if allow_non_visible {
            Window::identify_any(h, token())?
        } else {
            Window::identify(h, token())?
        })
    } else {
        None
    };

    if let Some(i) = entries.iter().position(|e| {
        e.owner == owner
            && match &w {
                Some(win) => {
                    e.window.raw == win.raw
                        && e.window.pid == win.pid
                        && e.window.thread == win.thread
                        && e.window.class == win.class
                }
                None => a["window_id"] == e.window.id,
            }
    }) {
        let mut e = entries.remove(i).unwrap();
        let check_res = if allow_non_visible {
            e.window.check_exists()
        } else {
            e.window.check()
        };
        if let Err(err) = check_res {
            // Keep still-existing minimized/hidden entry in the table so desktop_window can restore it.
            if e.window.check_exists().is_ok() {
                entries.push_back(e);
            }
            return Err(err);
        }
        e.seen = Instant::now();
        let win = e.window.clone();
        entries.push_back(e);
        return Ok(win);
    }

    let window =
        w.ok_or("Window reference expired. Inspect by title or desktop_list_windows again.")?;
    if entries.len() >= WINDOW_CACHE_LIMIT {
        entries.pop_front();
    }
    entries.push_back(Entry {
        owner,
        window: window.clone(),
        seen: Instant::now(),
        snapshot: None,
    });
    Ok(window)
}

pub fn select(a: &Value, ctx: &ToolContext) -> Result<Window, String> {
    select_impl(a, ctx, false)
}

pub(crate) fn select_any(a: &Value, ctx: &ToolContext) -> Result<Window, String> {
    select_impl(a, ctx, true)
}

pub(crate) fn activate_window(hwnd: HWND) -> Result<(), String> {
    unsafe {
        if hwnd.0.is_null() || !IsWindow(Some(hwnd)).as_bool() {
            return Err("Target window no longer exists.".into());
        }
        let elevated_blocked = !current_process_elevated() && is_window_elevated(hwnd);

        let was_visible = IsWindowVisible(hwnd).as_bool();
        let was_iconic = IsIconic(hwnd).as_bool();
        if !was_visible {
            let _ = ShowWindow(hwnd, SW_SHOW);
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
        } else if was_iconic {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }

        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);

        if GetForegroundWindow() != hwnd {
            let fg = GetForegroundWindow();
            let cur_tid = GetCurrentThreadId();
            let fg_tid = if !fg.0.is_null() {
                GetWindowThreadProcessId(fg, None)
            } else {
                0
            };
            let target_tid = GetWindowThreadProcessId(hwnd, None);

            let attached_fg = fg_tid != 0
                && fg_tid != cur_tid
                && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
            let attached_target = target_tid != 0
                && target_tid != cur_tid
                && target_tid != fg_tid
                && AttachThreadInput(cur_tid, target_tid, true).as_bool();

            if !IsWindowVisible(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
            } else if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            } else {
                let _ = ShowWindow(hwnd, SW_SHOW);
            }
            let _ = BringWindowToTop(hwnd);
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOP),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            let _ = SetForegroundWindow(hwnd);

            if attached_target {
                let _ = AttachThreadInput(cur_tid, target_tid, false);
            }
            if attached_fg {
                let _ = AttachThreadInput(cur_tid, fg_tid, false);
            }
        }

        // If foreground lock still prevented activation, pulse TOPMOST -> NOTOPMOST to uncover
        // the window in Z-order (fails cleanly under UIPI for elevated windows).
        if GetForegroundWindow() != hwnd {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE,
            );
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_NOTOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            let _ = SetForegroundWindow(hwnd);
        }

        // Brief settle window for DWM / app message pump.
        for _ in 0..4 {
            if IsWindowVisible(hwnd).as_bool()
                && !IsIconic(hwnd).as_bool()
                && GetForegroundWindow() == hwnd
            {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(15));
        }

        if elevated_blocked
            && (!IsWindowVisible(hwnd).as_bool()
                || IsIconic(hwnd).as_bool()
                || GetForegroundWindow() != hwnd)
        {
            return Err(
                "Target window is running elevated (Administrator) while Gestu is not. Windows UIPI blocks focusing/activating elevated windows; ask the user or run Gestu as Administrator."
                    .into(),
            );
        }

        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return Err(
                "Window remained hidden or minimized after restore attempt (e.g. tray-locked app)."
                    .into(),
            );
        }
        Ok(())
    }
}

/// Attempts a safe single-instance executable relaunch for a `hidden_tray` process so apps like
/// MSI Afterburner, Discord, Steam, or OBS restore their real UI cleanly rather than exposing a
/// blank MFC/Afx frame via raw `ShowWindow(SW_SHOW)`.
///
/// Returns:
/// - `Ok(Some((exe_path, Some(window))))` if relaunch succeeded and a real visible window surfaced.
/// - `Ok(Some((exe_path, None)))` if `ShellExecuteW` ran but no matching visible window surfaced within `wait_ms`.
/// - `Ok(None)` if the process exe could not be resolved, failed validation, or `ShellExecuteW` errored.
async fn try_relaunch_hidden_tray_app(
    pid: u32,
    proc_name: &str,
    before_visible_hwnds: &HashSet<usize>,
    wait_ms: u64,
) -> Result<Option<(String, Option<EnumeratedWindow>)>, String> {
    let Some(exe_path) = process_path_for_pid(pid) else {
        return Ok(None);
    };
    if !Path::new(&exe_path).is_file() {
        return Ok(None);
    }
    if validate_resolved_launch_target(&exe_path, None).is_err() {
        return Ok(None);
    }
    let exe_for_launch = exe_path.clone();
    let launch_res = tokio::task::spawn_blocking(move || shell_execute_open(&exe_for_launch, None))
        .await
        .map_err(|e| e.to_string())?;
    if launch_res.is_err() {
        return Ok(None);
    }

    let proc_lower = proc_name.trim().to_ascii_lowercase();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(wait_ms);
    loop {
        control::check()?;
        let (now_windows, monitors) = enumerate_windows_raw(None, true, false);
        let is_good_visible = |w: &EnumeratedWindow| {
            matches!(w.state, "visible" | "maximized")
                && has_meaningful_window_rect(w.rect)
                && rect_intersects_any_monitor(w.rect, &monitors)
        };
        if let Some(found) = now_windows
            .iter()
            .find(|w| w.pid == pid && is_good_visible(w))
        {
            return Ok(Some((exe_path, Some(found.clone()))));
        }
        if !proc_lower.is_empty()
            && let Some(found) = now_windows.iter().find(|w| {
                !before_visible_hwnds.contains(&w.hwnd_raw)
                    && w.process_name.eq_ignore_ascii_case(&proc_lower)
                    && is_good_visible(w)
            })
        {
            return Ok(Some((exe_path, Some(found.clone()))));
        }
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(75)).await;
    }

    Ok(Some((exe_path, None)))
}

pub fn normalize_window_action(raw: &str) -> Result<&'static str, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "focus" => Ok("focus"),
        "restore" => Ok("restore"),
        "show_background" | "restore_background" => Ok("show_background"),
        "minimize" => Ok("minimize"),
        "maximize" => Ok("maximize"),
        "move_resize" => Ok("move_resize"),
        "snap" => Ok("snap"),
        "close" => Ok("close"),
        other => Err(format!(
            "Unknown desktop_window action '{other}'. Expected focus, restore, show_background, minimize, maximize, move_resize, snap, or close."
        )),
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_window_action_local(
    hwnd: HWND,
    action: &str,
    x_arg: Option<i32>,
    y_arg: Option<i32>,
    width_arg: Option<i32>,
    height_arg: Option<i32>,
    snap_arg: Option<&str>,
    monitor_index: Option<usize>,
    was_hidden_tray: bool,
) -> Result<(), String> {
    unsafe {
        if hwnd.0.is_null() || !IsWindow(Some(hwnd)).as_bool() {
            return Err("Target window closed or no longer exists before action ran.".into());
        }
        let elevated_blocked = !current_process_elevated() && is_window_elevated(hwnd);

        match action {
            "focus" => {
                activate_window(hwnd)?;
                if was_hidden_tray {
                    verify_revealed_hidden_window(hwnd)?;
                }
            }
            "restore" => {
                if !IsWindowVisible(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_SHOW);
                }
                let _ = ShowWindow(hwnd, SW_RESTORE);
                activate_window(hwnd)?;
                if was_hidden_tray {
                    verify_revealed_hidden_window(hwnd)?;
                }
            }
            "show_background" | "restore_background" => {
                let was_iconic = IsIconic(hwnd).as_bool();
                let was_visible = IsWindowVisible(hwnd).as_bool();
                if was_iconic || !was_visible {
                    let _ = ShowWindowAsync(hwnd, SW_SHOWNOACTIVATE);
                    for _ in 0..6 {
                        if IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(15));
                    }
                }
                if elevated_blocked
                    && (!IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool())
                {
                    return Err(uipi_blocked_error());
                }
                if was_hidden_tray {
                    verify_revealed_hidden_window(hwnd)?;
                }
            }
            "minimize" => {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
                std::thread::sleep(Duration::from_millis(25));
                if !IsIconic(hwnd).as_bool() && elevated_blocked {
                    return Err(uipi_blocked_error());
                }
            }
            "maximize" => {
                if !IsWindowVisible(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_SHOW);
                }
                let _ = ShowWindow(hwnd, SW_MAXIMIZE);
                let _ = activate_window(hwnd);
                std::thread::sleep(Duration::from_millis(25));
                if !IsZoomed(hwnd).as_bool() && elevated_blocked {
                    return Err(uipi_blocked_error());
                }
            }
            "move_resize" => {
                if !IsWindowVisible(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_SHOW);
                }
                if IsIconic(hwnd).as_bool() || IsZoomed(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
                }
                let cur = window_rect(hwnd);
                let x = x_arg.unwrap_or(cur[0]);
                let y = y_arg.unwrap_or(cur[1]);
                let w = width_arg.unwrap_or(cur[2].max(100));
                let h = height_arg.unwrap_or(cur[3].max(100));
                let insets = dwm_frame_insets(hwnd);
                let [ax, ay, aw, ah] = compensate_dwm_rect([x, y, w, h], insets);
                if let Err(e) = SetWindowPos(
                    hwnd,
                    Some(HWND_TOP),
                    ax,
                    ay,
                    aw,
                    ah,
                    SWP_SHOWWINDOW | SWP_NOACTIVATE,
                ) {
                    return Err(diagnose_input_error(
                        hwnd,
                        format!("SetWindowPos failed: {e}"),
                    ));
                }
            }
            "snap" => {
                let snap = snap_arg.unwrap_or("");
                let work = monitor_work_area(hwnd, monitor_index);
                if !IsWindowVisible(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_SHOW);
                }
                if IsIconic(hwnd).as_bool() || IsZoomed(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
                }
                let cur = window_rect(hwnd);
                let desired = compute_snap_rect(work, cur, snap)?;
                let insets = dwm_frame_insets(hwnd);
                let [ax, ay, aw, ah] = compensate_dwm_rect(desired, insets);
                if let Err(e) = SetWindowPos(hwnd, Some(HWND_TOP), ax, ay, aw, ah, SWP_SHOWWINDOW) {
                    return Err(diagnose_input_error(
                        hwnd,
                        format!("SetWindowPos failed: {e}"),
                    ));
                }
                // If snapping across monitors with different DPI changed DWM border insets,
                // apply one quick refinement pass so edges sit pixel-flush.
                let new_insets = dwm_frame_insets(hwnd);
                if new_insets != insets {
                    let [bx, by, bw, bh] = compensate_dwm_rect(desired, new_insets);
                    let _ = SetWindowPos(hwnd, Some(HWND_TOP), bx, by, bw, bh, SWP_SHOWWINDOW);
                }
                let _ = activate_window(hwnd);
            }
            "close" => {
                if let Err(e) = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) {
                    return Err(diagnose_input_error(hwnd, format!("WM_CLOSE failed: {e}")));
                }
            }
            _ => return Err("Unknown action".into()),
        }
        Ok(())
    }
}

pub(crate) async fn manage_window(a: Value, ctx: &ToolContext) -> Result<Value, String> {
    manage_window_confirmed(a, ctx, true).await
}

pub(crate) async fn manage_window_confirmed(
    a: Value,
    ctx: &ToolContext,
    require_confirm: bool,
) -> Result<Value, String> {
    let raw_action = a["action"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("Missing action")?;
    let action = normalize_window_action(raw_action)?.to_string();

    let win = select_any(&a, ctx)?;
    let snap_arg = a["snap"].as_str().map(str::trim).filter(|s| !s.is_empty());
    if action == "snap" {
        let s = snap_arg.ok_or("action='snap' requires snap position (left, right, top_left, top_right, bottom_left, bottom_right, center)")?;
        // Pre-validate snap value before asking confirmation.
        let _ = compute_snap_rect([0, 0, 1920, 1080], [0, 0, 800, 600], s)?;
    }
    if action == "move_resize" {
        let any_geom = ["x", "y", "width", "height"]
            .iter()
            .any(|k| a.get(*k).is_some());
        if !any_geom {
            return Err("action='move_resize' requires at least one of x, y, width, height".into());
        }
        if let Some(w) = a.get("width")
            && w.as_i64().is_none_or(|n| n <= 0)
        {
            return Err("Invalid width".into());
        }
        if let Some(h) = a.get("height")
            && h.as_i64().is_none_or(|n| n <= 0)
        {
            return Err("Invalid height".into());
        }
    }

    let title = window_title(win.handle());
    let proc_name = process_name_for_pid(win.pid).unwrap_or_default();
    if require_confirm {
        let detail = format!("{action} window '{}' ({proc_name}, id={})", title, win.id);
        if !confirm_desktop(ctx, &format!("desktop_window:{action}"), &detail).await {
            return Err("Desktop action declined".into());
        }
    }

    // Foreground-activating window actions yield cleanly if the user is actively typing/clicking.
    // Level 3 `show_background` and non-activating actions bypass InputGap.
    if matches!(action.as_str(), "focus" | "restore" | "maximize")
        && !crate::input_watch::is_broker_process()
    {
        if let Err(busy) = crate::input_watch::wait_for_input_gap_async(
            crate::input_watch::InputGapKind::Activate,
        )
        .await
        {
            control::check()?;
            return Err(busy.to_string());
        }
    }

    if require_confirm {
        control::claim(
            "desktop",
            None,
            &format!("desktop_window:{action}:{}", win.id),
        )?;
    } else {
        control::check()?;
    }
    let is_bg_action = action == "show_background";
    let _control_active = (!is_bg_action).then(ControlActiveGuard::arm);
    let _activity = (!is_bg_action).then(crate::activity::input);
    crate::input_watch::record_agent_window_action(win.hwnd_u64());

    // For hidden_tray apps on focus/restore, prefer safe single-instance exe relaunch BEFORE
    // falling back to raw ShowWindow(SW_SHOW) (which can expose a blank MFC/Afx frame).
    let was_hidden_tray = window_state(win.handle()) == "hidden_tray";
    if was_hidden_tray && matches!(action.as_str(), "focus" | "restore") {
        let (before_windows, _) = enumerate_windows_raw(None, true, false);
        let before_visible: HashSet<usize> = before_windows.iter().map(|w| w.hwnd_raw).collect();
        if let Some((exe, Some(revealed))) =
            try_relaunch_hidden_tray_app(win.pid, &proc_name, &before_visible, 1500).await?
        {
            let revealed_raw = revealed.hwnd_raw;
            if revealed.elevated && !current_process_elevated() {
                let data_dir = ctx.data_dir.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    crate::elevated_broker::window_action(
                        &data_dir,
                        revealed_raw as u64,
                        "focus",
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        false,
                    )
                })
                .await;
            } else {
                let _ = tokio::task::spawn_blocking(move || {
                    activate_window(HWND(revealed_raw as *mut _))
                })
                .await;
            }
            capture::invalidate();
            let reg = register_hwnd(revealed.hwnd(), ctx)?;
            let revealed_title = window_title(reg.handle());
            crate::input_watch::record_agent_window_action(reg.hwnd_u64());
            crate::input_watch::watch_window(reg.hwnd_u64(), &revealed_title);
            return Ok(json!({
                "success": true,
                "action": action,
                "restored_via": "single_instance_relaunch",
                "target": exe,
                "window_id": reg.id,
                "title": revealed_title,
                "process_name": revealed.process_name,
                "pid": revealed.pid,
                "elevated": is_pid_elevated(revealed.pid),
                "state": window_state(reg.handle()),
                "rect": window_rect(reg.handle()),
                "active_window": read_active_window_for(ctx),
            }));
        }
    }

    let fg_before_raw = unsafe { GetForegroundWindow().0 as usize };
    let was_minimized = unsafe { IsIconic(win.handle()).as_bool() };

    let hwnd_raw = win.handle().0 as usize;
    let action_clone = action.clone();
    let x_arg = a["x"].as_i64().map(|n| n as i32);
    let y_arg = a["y"].as_i64().map(|n| n as i32);
    let w_arg = a["width"].as_i64().map(|n| n as i32);
    let h_arg = a["height"].as_i64().map(|n| n as i32);
    let snap_owned = snap_arg.map(str::to_string);
    let mon_idx = a["monitor_index"].as_u64().map(|n| n as usize);
    let use_broker = !current_process_elevated() && is_window_elevated(win.handle());

    if use_broker {
        let data_dir = ctx.data_dir.clone();
        tokio::task::spawn_blocking(move || {
            crate::elevated_broker::window_action(
                &data_dir,
                hwnd_raw as u64,
                &action_clone,
                x_arg,
                y_arg,
                w_arg,
                h_arg,
                snap_owned,
                mon_idx,
                was_hidden_tray,
            )
        })
        .await
        .map_err(|e| e.to_string())??;
    } else {
        tokio::task::spawn_blocking(move || {
            execute_window_action_local(
                HWND(hwnd_raw as *mut _),
                &action_clone,
                x_arg,
                y_arg,
                w_arg,
                h_arg,
                snap_owned.as_deref(),
                mon_idx,
                was_hidden_tray,
            )
        })
        .await
        .map_err(|e| e.to_string())??;
    }

    capture::invalidate();
    let still_exists = unsafe { IsWindow(Some(win.handle())).as_bool() };
    let final_title = if still_exists {
        window_title(win.handle())
    } else {
        title
    };
    crate::input_watch::record_agent_window_action(win.hwnd_u64());
    if still_exists && action != "close" {
        crate::input_watch::watch_window(win.hwnd_u64(), &final_title);
    } else {
        native::clear_uia_diff_cache_for_hwnd(win.hwnd_u64());
    }
    let rect = if still_exists {
        window_rect(win.handle())
    } else {
        [0, 0, 0, 0]
    };
    let state = if still_exists {
        window_state(win.handle())
    } else {
        "closed"
    };
    let mut out = json!({
        "success": true,
        "action": action,
        "window_id": win.id,
        "title": final_title,
        "process_name": proc_name,
        "pid": win.pid,
        "elevated": is_pid_elevated(win.pid),
        "state": state,
        "rect": rect,
        "active_window": read_active_window_for(ctx),
    });
    if action == "show_background" {
        let fg_after_raw = unsafe { GetForegroundWindow().0 as usize };
        out["was_minimized"] = json!(was_minimized);
        out["foreground_changed"] = json!(fg_after_raw != fg_before_raw);
    }
    Ok(out)
}

// --- desktop_launch_app helpers ---------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LaunchRequest {
    MsSettingsUri(String),
    BuiltinAppUri(String),
    App { name: String, args: Option<String> },
}

const SAFE_BUILTIN_APP_URIS: &[(&str, &str, &[&str])] = &[
    (
        "calculator:",
        "calculator",
        &["calculatorapp.exe", "calc.exe"],
    ),
    (
        "ms-photos:",
        "photos",
        &["photos.exe", "microsoft.photos.exe"],
    ),
    ("ms-windows-store:", "store", &["winstore.app.exe"]),
    ("ms-clock:", "clock", &["time.exe"]),
    ("ms-screenclip:", "snipping tool", &["snippingtool.exe"]),
    ("ms-paint:", "paint", &["mspaint.exe"]),
];

const SHELL_METACHARS: &[char] = &[
    ';', '&', '|', '`', '$', '<', '>', '^', '%', '\n', '\r', '\0',
];

const DISALLOWED_SCRIPT_EXTS: &[&str] = &[
    "bat", "cmd", "ps1", "vbs", "vbe", "js", "jse", "hta", "wsf", "wsh",
];

fn is_disallowed_script_extension(path_str: &str) -> bool {
    Path::new(path_str.trim())
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            DISALLOWED_SCRIPT_EXTS
                .iter()
                .any(|bad| ext.eq_ignore_ascii_case(bad))
        })
}

fn is_restricted_shell_host(app_lower: &str) -> bool {
    let trimmed = app_lower.trim();
    let stem = Path::new(trimmed)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(trimmed)
        .trim();
    let matches_exact = |s: &str| {
        matches!(
            s,
            "cmd"
                | "command prompt"
                | "powershell"
                | "windows powershell"
                | "pwsh"
                | "windows terminal"
                | "terminal"
                | "wt"
                | "windowsterminal"
                | "wsl"
                | "bash"
                | "sh"
                | "conhost"
                | "wscript"
                | "cscript"
                | "mshta"
                | "rundll32"
                | "regsvr32"
                | "certutil"
                | "bitsadmin"
        )
    };
    matches_exact(trimmed)
        || matches_exact(stem)
        || stem.contains("powershell")
        || stem.contains("command prompt")
}

pub(crate) fn validate_resolved_launch_target(
    target: &str,
    args: Option<&str>,
) -> Result<(), String> {
    let trimmed = target.trim();
    if trimmed.starts_with(r"\\") || trimmed.starts_with("//") {
        return Err("UNC / network paths are not allowed in desktop_launch_app.".into());
    }
    if is_disallowed_script_extension(trimmed) {
        return Err(
            "Direct execution of script/batch files via desktop_launch_app is blocked. Use execute_shell_command instead."
                .into(),
        );
    }
    if args.is_some_and(|a| !a.trim().is_empty())
        && is_restricted_shell_host(&trimmed.to_ascii_lowercase())
    {
        return Err(
            "Passing arguments to shell/script interpreters via desktop_launch_app is blocked. Use execute_shell_command instead."
                .into(),
        );
    }
    Ok(())
}

pub(crate) fn validate_launch_request(
    app: &str,
    args: Option<&str>,
) -> Result<LaunchRequest, String> {
    let app_trimmed = app.trim();
    if app_trimmed.is_empty() || app_trimmed.len() > 512 {
        return Err("Invalid app name or path (expected 1..512 characters).".into());
    }
    if app_trimmed
        .chars()
        .any(|c| c.is_control() || SHELL_METACHARS.contains(&c) || c == '"' || c == '\'')
    {
        return Err("App name/path contains disallowed shell metacharacters or quotes.".into());
    }
    if app_trimmed.starts_with(r"\\") || app_trimmed.starts_with("//") {
        return Err("UNC / network paths are not allowed in desktop_launch_app.".into());
    }
    let clean_args = match args {
        Some(raw) => {
            let t = raw.trim();
            if t.is_empty() {
                None
            } else {
                if t.len() > 1024
                    || t.chars()
                        .any(|c| c.is_control() || SHELL_METACHARS.contains(&c))
                {
                    return Err("Launch args contain disallowed shell metacharacters.".into());
                }
                Some(t.to_string())
            }
        }
        None => None,
    };

    let lower = app_trimmed.to_ascii_lowercase();
    if lower.starts_with("ms-settings:") {
        if clean_args.is_some() {
            return Err("ms-settings: URIs do not accept extra args.".into());
        }
        let suffix = &app_trimmed["ms-settings:".len()..];
        if suffix.contains("..")
            || !suffix
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '/' | ':'))
        {
            return Err("Invalid ms-settings: URI.".into());
        }
        return Ok(LaunchRequest::MsSettingsUri(app_trimmed.to_string()));
    }

    if let Some(&(prefix, _, _)) = SAFE_BUILTIN_APP_URIS
        .iter()
        .find(|(prefix, _, _)| lower.starts_with(prefix))
    {
        if clean_args.is_some() {
            return Err(format!("{prefix} URIs do not accept extra args."));
        }
        let suffix = &app_trimmed[prefix.len()..];
        if suffix.contains("..")
            || !suffix
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '/' | ':'))
        {
            return Err(format!("Invalid {prefix} URI."));
        }
        return Ok(LaunchRequest::BuiltinAppUri(app_trimmed.to_string()));
    }

    // Reject non-drive URI schemes (e.g. http:, file:, javascript:, cmd:, shell:)
    // and NTFS alternate data streams / extra colons after the drive prefix.
    let is_windows_drive_path = app_trimmed.len() >= 3
        && app_trimmed.as_bytes()[0].is_ascii_alphabetic()
        && app_trimmed.as_bytes()[1] == b':'
        && matches!(app_trimmed.as_bytes()[2], b'\\' | b'/')
        && !app_trimmed[2..].contains(':');
    if app_trimmed.contains(':') && !is_windows_drive_path {
        return Err(
            "Only safe built-in Windows URIs (ms-settings:, calculator:, ms-photos:, ms-windows-store:, ms-clock:, ms-screenclip:, ms-paint:), application names, or local file paths (without alternate data streams) are allowed in desktop_launch_app."
                .into(),
        );
    }

    if is_disallowed_script_extension(app_trimmed) {
        return Err(
            "Direct execution of script/batch files via desktop_launch_app is blocked. Use execute_shell_command instead."
                .into(),
        );
    }

    if clean_args.is_some() && is_restricted_shell_host(&lower) {
        return Err(
            "Passing arguments to shell/script interpreters via desktop_launch_app is blocked. Use execute_shell_command instead."
                .into(),
        );
    }

    Ok(LaunchRequest::App {
        name: app_trimmed.to_string(),
        args: clean_args,
    })
}

fn known_app_aliases(name_lower: &str) -> (&'static [&'static str], Option<&'static str>) {
    match name_lower {
        "task manager" | "taskmgr" | "taskmgr.exe" => (&["taskmgr.exe"], None),
        "msi afterburner" | "afterburner" | "msiafterburner" => (&["msiafterburner.exe"], None),
        "rtss" | "rivatuner" | "rivatuner statistics server" => (&["rtss.exe"], None),
        "notepad" | "notepad.exe" => (&["notepad.exe"], None),
        "calculator" | "calc" | "calc.exe" => {
            (&["calculatorapp.exe", "calc.exe"], Some("calculator:"))
        }
        "settings" | "windows settings" | "system settings" => {
            (&["systemsettings.exe"], Some("ms-settings:"))
        }
        "paint" | "mspaint" | "mspaint.exe" => (&["mspaint.exe"], Some("ms-paint:")),
        "file explorer" | "explorer" | "explorer.exe" => (&["explorer.exe"], None),
        "windows terminal" | "terminal" | "wt" => (&["windowsterminal.exe", "wt.exe"], None),
        "snipping tool" | "snip" => (&["snippingtool.exe"], Some("ms-screenclip:")),
        "edge" | "microsoft edge" | "msedge" => (&["msedge.exe"], None),
        "chrome" | "google chrome" => (&["chrome.exe"], None),
        "firefox" | "mozilla firefox" => (&["firefox.exe"], None),
        "vscode" | "vs code" | "visual studio code" => (&["code.exe"], None),
        "discord" => (&["discord.exe"], None),
        "spotify" => (&["spotify.exe"], None),
        "steam" => (&["steam.exe"], None),
        "obs" | "obs studio" => (&["obs64.exe", "obs32.exe"], None),
        "control panel" => (&["control.exe"], None),
        "device manager" => (&["mmc.exe"], None),
        "store" | "microsoft store" => (&["winstore.app.exe"], Some("ms-windows-store:")),
        "photos" => (&["photos.exe", "microsoft.photos.exe"], Some("ms-photos:")),
        "clock" => (&["time.exe"], Some("ms-clock:")),
        _ => (&[], None),
    }
}

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn shell_execute_open(target: &str, args: Option<&str>) -> Result<(), String> {
    unsafe {
        let verb = wide_null("open");
        let file = wide_null(target);
        let params_buf = args.map(wide_null);
        let params = params_buf
            .as_ref()
            .map(|b| PCWSTR(b.as_ptr()))
            .unwrap_or(PCWSTR::null());
        let hinst = ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            params,
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        let code = hinst.0 as isize;
        if code <= 32 {
            return Err(format!(
                "ShellExecuteW failed for '{target}' (Win32 error code {code})"
            ));
        }
        Ok(())
    }
}

fn score_name_match(candidate: &str, query_lower: &str) -> i32 {
    let cand_lower = candidate.trim().to_ascii_lowercase();
    if cand_lower.is_empty() {
        return 0;
    }
    if cand_lower == query_lower {
        return 100;
    }
    let cand_no_exe = cand_lower.strip_suffix(".exe").unwrap_or(&cand_lower);
    let q_no_exe = query_lower.strip_suffix(".exe").unwrap_or(query_lower);
    if cand_no_exe == q_no_exe {
        return 95;
    }
    if cand_lower.starts_with(query_lower) {
        return 80;
    }
    if cand_lower.split_whitespace().any(|w| w == query_lower) {
        return 70;
    }
    if cand_lower.contains(query_lower) {
        return 60;
    }
    // Match multi-word query where every token appears in candidate.
    let tokens: Vec<&str> = query_lower.split_whitespace().collect();
    if tokens.len() > 1 && tokens.iter().all(|t| cand_lower.contains(t)) {
        return 55;
    }
    0
}

fn collect_lnk_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 3 || out.len() >= 1024 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= 1024 {
            break;
        }
        let path = entry.path();
        if let Ok(ft) = entry.file_type() {
            if ft.is_dir() {
                collect_lnk_files(&path, depth + 1, out);
            } else if ft.is_file()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
            {
                out.push(path);
            }
        }
    }
}

fn scan_start_menu_lnk(query_lower: &str) -> Option<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(appdata) = std::env::var("APPDATA") {
        dirs.push(
            PathBuf::from(appdata)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    if let Ok(progdata) = std::env::var("PROGRAMDATA") {
        dirs.push(
            PathBuf::from(progdata)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    let mut lnks = Vec::new();
    for dir in dirs {
        collect_lnk_files(&dir, 0, &mut lnks);
    }
    let mut best: Option<(i32, usize, PathBuf)> = None;
    for path in lnks {
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let score = score_name_match(stem, query_lower);
        if score <= 0 {
            continue;
        }
        // Prefer shorter stem names on equal score (e.g. "MSI Afterburner" over "Uninstall MSI Afterburner").
        let penalty = if stem.to_ascii_lowercase().contains("uninstall") {
            -40
        } else {
            0
        };
        let final_score = score + penalty;
        if final_score <= 0 {
            continue;
        }
        let len = stem.len();
        match &best {
            Some((bs, bl, _)) if *bs > final_score || (*bs == final_score && *bl <= len) => {}
            _ => best = Some((final_score, len, path)),
        }
    }
    best.map(|(_, _, p)| p)
}

fn expand_env_vars(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('%') {
            let var_name = &after[..end];
            if !var_name.is_empty()
                && let Ok(val) = std::env::var(var_name)
            {
                out.push_str(&val);
            } else {
                out.push('%');
                out.push_str(var_name);
                out.push('%');
            }
            rest = &after[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn read_registry_default_path(root: HKEY, subkey: &str) -> Option<PathBuf> {
    unsafe {
        let subkey_w = wide_null(subkey);
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            root,
            PCWSTR(subkey_w.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return None;
        }
        let mut ty = REG_VALUE_TYPE::default();
        let mut bytes = 0u32;
        let query_res = RegQueryValueExW(
            hkey,
            PCWSTR::null(),
            None,
            Some(&mut ty),
            None,
            Some(&mut bytes),
        );
        if query_res.is_err() || bytes == 0 || (ty != REG_SZ && ty != REG_EXPAND_SZ) {
            let _ = RegCloseKey(hkey);
            return None;
        }
        let mut buf = vec![0u8; bytes as usize];
        let ok = RegQueryValueExW(
            hkey,
            PCWSTR::null(),
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr()),
            Some(&mut bytes),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if !ok {
            return None;
        }
        let wide: Vec<u16> = buf
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&u| u != 0)
            .collect();
        let raw = String::from_utf16_lossy(&wide);
        let unquoted = raw.trim().trim_matches('"');
        let expanded = if ty == REG_EXPAND_SZ || unquoted.contains('%') {
            expand_env_vars(unquoted)
        } else {
            unquoted.to_string()
        };
        let path = PathBuf::from(expanded);
        path.is_file().then_some(path)
    }
}

fn lookup_app_paths_registry(query: &str, aliases: &[&str]) -> Option<PathBuf> {
    let base = r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths";
    let mut candidates = Vec::new();
    for a in aliases {
        candidates.push((*a).to_string());
    }
    let q = query.trim();
    candidates.push(q.to_string());
    if !q.to_ascii_lowercase().ends_with(".exe") {
        candidates.push(format!("{q}.exe"));
    }
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        for c in &candidates {
            if let Some(p) = read_registry_default_path(root, &format!(r"{base}\{c}")) {
                return Some(p);
            }
        }
    }
    // Quick subkey enumeration fallback (~30-80 keys, <1ms).
    let q_lower = q.to_ascii_lowercase();
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        unsafe {
            let base_w = wide_null(base);
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(root, PCWSTR(base_w.as_ptr()), Some(0), KEY_READ, &mut hkey).is_err() {
                continue;
            }
            let mut idx = 0u32;
            let mut best: Option<(i32, PathBuf)> = None;
            loop {
                let mut name_buf = [0u16; 256];
                let mut name_len = name_buf.len() as u32;
                if RegEnumKeyExW(
                    hkey,
                    idx,
                    Some(PWSTR(name_buf.as_mut_ptr())),
                    &mut name_len,
                    None,
                    None,
                    None,
                    None,
                )
                .is_err()
                {
                    break;
                }
                idx += 1;
                let sub = String::from_utf16_lossy(&name_buf[..name_len as usize]);
                let score = score_name_match(&sub, &q_lower);
                if score >= 60
                    && let Some(p) = read_registry_default_path(root, &format!(r"{base}\{sub}"))
                    && best.as_ref().is_none_or(|(bs, _)| score > *bs)
                {
                    best = Some((score, p));
                }
            }
            let _ = RegCloseKey(hkey);
            if let Some((_, p)) = best {
                return Some(p);
            }
        }
    }
    None
}

fn lookup_on_path(query: &str, aliases: &[&str]) -> Option<PathBuf> {
    let mut names: Vec<String> = aliases.iter().map(|s| (*s).to_string()).collect();
    let q = query.trim();
    if !q.contains(' ') && !q.contains('\\') && !q.contains('/') {
        names.push(q.to_string());
        if !q.to_ascii_lowercase().ends_with(".exe") {
            names.push(format!("{q}.exe"));
        }
    }
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(path_var) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path_var));
    }
    if let Ok(sys_root) = std::env::var("SystemRoot") {
        dirs.push(PathBuf::from(&sys_root).join("System32"));
        dirs.push(PathBuf::from(&sys_root));
    }
    for name in &names {
        for dir in &dirs {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

// --- Native Win32 COM StartApps (`AppsFolder`) Discovery & Activation --------

/// Entry discovered natively from Windows `FOLDERID_AppsFolder` (both Store/UWP/MSIX
/// and registered Win32 Start Menu apps) without invoking PowerShell.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StartAppEntry {
    pub name: String,
    pub aumid: String,
    pub exe_path: Option<String>,
    pub is_running: bool,
}

const MAX_START_APPS_SCAN: usize = 2000;
const START_APPS_CACHE_TTL: Duration = Duration::from_secs(60);

/// `PKEY_AppUserModel_ID` = `{9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}`, pid `5`.
const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid: 5,
};

/// `PKEY_Link_TargetParsingPath` = `{B9B4B3FC-2B51-4A42-B5D8-324146AFCF25}`, pid `2`.
const PKEY_LINK_TARGET_PARSING_PATH: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xb9b4b3fc_2b51_4a42_b5d8_324146afcf25),
    pid: 2,
};

static START_APPS_CACHE: Mutex<Option<(Instant, Vec<StartAppEntry>)>> = Mutex::new(None);

struct ComStaGuard(bool);

impl ComStaGuard {
    fn init() -> Result<Self, String> {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_ok() {
            Ok(Self(true))
        } else {
            Err(format!("CoInitializeEx(STA) failed: 0x{:08X}", hr.0 as u32))
        }
    }
}

impl Drop for ComStaGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

fn run_on_sta_thread<T: Send + 'static>(
    thread_name: &str,
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    std::thread::Builder::new()
        .name(thread_name.into())
        .spawn(move || {
            let _com = ComStaGuard::init()?;
            f()
        })
        .map_err(|e| format!("Failed spawning STA COM helper '{thread_name}': {e}"))?
        .join()
        .map_err(|_| format!("STA COM helper '{thread_name}' panicked"))?
}

unsafe fn pwstr_to_string_and_free(pwstr: PWSTR) -> String {
    if pwstr.0.is_null() {
        return String::new();
    }
    let s = unsafe { pwstr.to_string().unwrap_or_default() };
    unsafe { CoTaskMemFree(Some(pwstr.0.cast())) };
    s
}

fn is_valid_drive_path(s: &str) -> bool {
    s.len() >= 3
        && s.as_bytes()[0].is_ascii_alphabetic()
        && s.as_bytes()[1] == b':'
        && matches!(s.as_bytes()[2], b'\\' | b'/')
        && !s[2..].contains(':')
}

/// Validates a Windows Application User Model ID (AUMID) for safe native COM activation.
/// Rejects empty/oversized inputs, control characters/null bytes, shell metacharacters,
/// quotes, UNC/network paths, `..` traversal, NTFS ADS / non-drive URI schemes, and scripts.
pub fn validate_aumid(aumid: &str) -> Result<String, String> {
    let trimmed = aumid.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return Err("Invalid AUMID (expected 1..512 characters).".into());
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || SHELL_METACHARS.contains(&c) || c == '"' || c == '\'')
    {
        return Err("AUMID contains disallowed control characters, quotes, or shell metacharacters.".into());
    }
    if trimmed.starts_with(r"\\") || trimmed.starts_with("//") {
        return Err("UNC / network paths are not allowed as an AUMID.".into());
    }
    if trimmed.contains("..") {
        return Err("Path traversal ('..') is not allowed in an AUMID.".into());
    }
    if trimmed.contains(':') && !is_valid_drive_path(trimmed) {
        return Err(
            "AUMID contains disallowed ':' (URI scheme or NTFS alternate data stream).".into(),
        );
    }
    if is_disallowed_script_extension(trimmed) {
        return Err("Script/batch targets are not allowed in launch_start_app_by_aumid.".into());
    }
    Ok(trimmed.to_string())
}

fn enumerate_start_apps_com() -> Result<Vec<StartAppEntry>, String> {
    run_on_sta_thread("gestu-appsfolder-enum", || unsafe {
        let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)
            .map_err(|e| format!("SHGetKnownFolderItem(AppsFolder) failed: {e}"))?;
        let enumerator: IEnumShellItems = folder
            .BindToHandler(None, &BHID_EnumItems)
            .map_err(|e| format!("BindToHandler(BHID_EnumItems) failed: {e}"))?;

        let mut entries: Vec<StartAppEntry> = Vec::with_capacity(128);
        let mut seen_aumids: HashMap<String, usize> = HashMap::new();
        let mut items: [Option<IShellItem>; 1] = [None];
        let mut scanned = 0usize;

        while scanned < MAX_START_APPS_SCAN {
            let mut fetched = 0u32;
            if enumerator.Next(&mut items, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            scanned += 1;
            let Some(item) = items[0].take() else {
                break;
            };

            let name = match item.GetDisplayName(SIGDN_NORMALDISPLAY) {
                Ok(raw) => pwstr_to_string_and_free(raw).trim().to_string(),
                Err(_) => continue,
            };
            if name.is_empty() {
                continue;
            }

            let item2 = item.cast::<IShellItem2>().ok();

            let mut aumid = item2
                .as_ref()
                .and_then(|i2| i2.GetString(&PKEY_APP_USER_MODEL_ID).ok())
                .map(|raw| pwstr_to_string_and_free(raw).trim().to_string())
                .unwrap_or_default();
            if aumid.is_empty() {
                aumid = item
                    .GetDisplayName(SIGDN_PARENTRELATIVEPARSING)
                    .ok()
                    .map(|raw| pwstr_to_string_and_free(raw).trim().to_string())
                    .unwrap_or_default();
            }
            if aumid.is_empty() {
                continue;
            }

            let exe_path = item2
                .as_ref()
                .and_then(|i2| i2.GetString(&PKEY_LINK_TARGET_PARSING_PATH).ok())
                .map(|raw| pwstr_to_string_and_free(raw).trim().to_string())
                .filter(|s| !s.is_empty())
                .map(|s| {
                    if s.contains('%') {
                        expand_env_vars(&s)
                    } else {
                        s
                    }
                })
                .or_else(|| {
                    item.GetDisplayName(SIGDN_FILESYSPATH)
                        .ok()
                        .map(|raw| pwstr_to_string_and_free(raw).trim().to_string())
                        .filter(|s| !s.is_empty())
                })
                .or_else(|| {
                    if is_valid_drive_path(&aumid) && aumid.to_ascii_lowercase().ends_with(".exe") {
                        Some(aumid.clone())
                    } else {
                        None
                    }
                });

            let key = aumid.to_ascii_lowercase();
            if let Some(&existing_idx) = seen_aumids.get(&key) {
                if entries[existing_idx].exe_path.is_none() && exe_path.is_some() {
                    entries[existing_idx].exe_path = exe_path;
                }
                continue;
            }
            seen_aumids.insert(key, entries.len());
            entries.push(StartAppEntry {
                name,
                aumid,
                exe_path,
                is_running: false,
            });
        }
        Ok(entries)
    })
}

#[derive(Clone, Debug)]
pub(crate) struct RunningWindowSnapshot {
    pub title: String,
    pub process_name: String,
    pub exe_path: Option<String>,
}

fn is_generic_host_exe(exe_lower: &str) -> bool {
    matches!(
        exe_lower,
        "applicationframehost.exe"
            | "rundll32.exe"
            | "mmc.exe"
            | "dllhost.exe"
            | "svchost.exe"
            | "conhost.exe"
            | "werfault.exe"
    )
}

fn is_start_app_running(entry: &StartAppEntry, running: &[RunningWindowSnapshot]) -> bool {
    if running.is_empty() {
        return false;
    }
    let name_lower = entry.name.trim().to_ascii_lowercase();
    let name_compact: String = name_lower
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let (aliases, _) = known_app_aliases(&name_lower);

    let entry_exe_lower = entry
        .exe_path
        .as_deref()
        .map(|p| p.trim().to_ascii_lowercase());
    let entry_exe_file = entry
        .exe_path
        .as_deref()
        .and_then(|p| Path::new(p.trim()).file_name())
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase);
    let aumid_exe_file = {
        let lower = entry.aumid.trim().to_ascii_lowercase();
        if lower.ends_with(".exe") {
            Path::new(&lower)
                .file_name()
                .and_then(|s| s.to_str())
                .map(str::to_string)
        } else {
            None
        }
    };

    for win in running {
        let win_proc = win.process_name.trim().to_ascii_lowercase();
        let win_stem = win_proc.strip_suffix(".exe").unwrap_or(&win_proc);
        let win_title = win.title.trim().to_ascii_lowercase();

        if let (Some(ep), Some(wp)) = (&entry_exe_lower, win.exe_path.as_deref())
            && wp.trim().eq_ignore_ascii_case(ep)
        {
            return true;
        }
        if let Some(ref ef) = entry_exe_file
            && !is_generic_host_exe(ef)
            && win_proc == *ef
        {
            return true;
        }
        if let Some(ref af) = aumid_exe_file
            && !is_generic_host_exe(af)
            && win_proc == *af
        {
            return true;
        }
        if !aliases.is_empty() && aliases.iter().any(|a| win_proc == *a) {
            return true;
        }
        if !name_lower.is_empty() {
            if win_title == name_lower
                || win_title.ends_with(&format!(" - {name_lower}"))
                || win_title.ends_with(&format!(" — {name_lower}"))
                || win_title.ends_with(&format!(" | {name_lower}"))
            {
                return true;
            }
            if name_compact.len() >= 4
                && !is_generic_host_exe(&win_proc)
                && win_stem == name_compact
            {
                return true;
            }
        }
    }
    false
}

fn start_app_match_tier(entry: &StartAppEntry, needle: &str) -> Option<u8> {
    let name_lower = entry.name.trim().to_ascii_lowercase();
    let aumid_lower = entry.aumid.trim().to_ascii_lowercase();
    let exe_lower = entry
        .exe_path
        .as_deref()
        .map(|p| p.trim().to_ascii_lowercase())
        .unwrap_or_default();

    let name_hit = name_lower.contains(needle);
    let aumid_hit = aumid_lower.contains(needle);
    let exe_hit = !exe_lower.is_empty() && exe_lower.contains(needle);
    if !name_hit && !aumid_hit && !exe_hit {
        return None;
    }

    let tier = if name_lower == needle {
        0
    } else if name_lower.starts_with(needle) {
        1
    } else if name_lower.split_whitespace().any(|w| w == needle) {
        2
    } else if name_hit {
        3
    } else {
        4
    };
    Some(tier)
}

pub(crate) fn filter_and_rank_start_apps(
    entries: &[StartAppEntry],
    running_windows: &[RunningWindowSnapshot],
    query: Option<&str>,
    max_matches: usize,
) -> Vec<StartAppEntry> {
    if max_matches == 0 {
        return Vec::new();
    }
    let needle = query
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    let mut ranked: Vec<(u8, u8, usize, String, StartAppEntry)> = Vec::new();
    for raw in entries {
        let tier = match needle.as_deref() {
            Some(q) => match start_app_match_tier(raw, q) {
                Some(t) => t,
                None => continue,
            },
            None => 0,
        };
        let mut item = raw.clone();
        item.is_running = is_start_app_running(&item, running_windows);
        let running_bucket = if item.is_running { 0u8 } else { 1u8 };
        let name_lower = item.name.to_ascii_lowercase();
        let name_len = item.name.len();
        ranked.push((running_bucket, tier, name_len, name_lower, item));
    }

    ranked.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| if needle.is_some() { a.2.cmp(&b.2) } else { std::cmp::Ordering::Equal })
            .then_with(|| a.3.cmp(&b.3))
            .then_with(|| a.4.aumid.cmp(&b.4.aumid))
    });

    ranked
        .into_iter()
        .take(max_matches)
        .map(|(_, _, _, _, item)| item)
        .collect()
}

fn pick_best_start_app_match<'a>(
    entries: &'a [StartAppEntry],
    query_lower: &str,
) -> Option<&'a StartAppEntry> {
    let mut best: Option<(i32, usize, &'a StartAppEntry)> = None;
    for entry in entries {
        let mut score = score_name_match(&entry.name, query_lower);
        score = score.max(score_name_match(&entry.aumid, query_lower));
        if let Some(exe) = entry.exe_path.as_deref()
            && let Some(stem) = Path::new(exe).file_stem().and_then(|s| s.to_str())
        {
            score = score.max(score_name_match(stem, query_lower));
        }
        if entry.name.to_ascii_lowercase().contains("uninstall") {
            score -= 40;
        }
        if score < 60 {
            continue;
        }
        let len = entry.name.len();
        match &best {
            Some((bs, bl, _)) if *bs > score || (*bs == score && *bl <= len) => {}
            _ => best = Some((score, len, entry)),
        }
    }
    best.map(|(_, _, e)| e)
}

fn live_running_window_snapshots() -> Vec<RunningWindowSnapshot> {
    let (windows, _) = enumerate_windows_raw(None, true, false);
    let mut path_cache: HashMap<u32, Option<String>> = HashMap::new();
    windows
        .into_iter()
        .map(|w| {
            let exe_path = path_cache
                .entry(w.pid)
                .or_insert_with(|| process_path_for_pid(w.pid))
                .clone();
            RunningWindowSnapshot {
                title: w.title,
                process_name: w.process_name,
                exe_path,
            }
        })
        .collect()
}

/// Discovers installed Start Menu & Store/UWP/MSIX apps natively via Win32 Shell COM
/// (`FOLDERID_AppsFolder`), caches the raw catalog for 60 seconds (`force_refresh` bypasses),
/// cross-references live visible windows to populate `is_running`, filters by optional
/// case-insensitive literal substring on `name`, `aumid`, or `exe_path`, and sorts with
/// running apps + exact/prefix matches first.
pub fn discover_start_apps(
    query: Option<&str>,
    max_matches: usize,
    force_refresh: bool,
) -> Result<Vec<StartAppEntry>, String> {
    let catalog = {
        let cached = if !force_refresh {
            let guard = START_APPS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .as_ref()
                .filter(|(at, _)| at.elapsed() < START_APPS_CACHE_TTL)
                .map(|(_, list)| list.clone())
        } else {
            None
        };
        if let Some(list) = cached {
            list
        } else {
            let fresh = enumerate_start_apps_com()?;
            let mut guard = START_APPS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some((Instant::now(), fresh.clone()));
            fresh
        }
    };

    let running = live_running_window_snapshots();
    Ok(filter_and_rank_start_apps(
        &catalog,
        &running,
        query,
        max_matches,
    ))
}

fn activate_start_app_pid(aumid: &str) -> Result<u32, String> {
    let clean = validate_aumid(aumid)?;
    run_on_sta_thread("gestu-aumid-activate", move || unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let mgr: IApplicationActivationManager = CoCreateInstance(
            &ApplicationActivationManager,
            None,
            CLSCTX_LOCAL_SERVER | CLSCTX_INPROC_SERVER,
        )
        .map_err(|e| format!("CoCreateInstance(ApplicationActivationManager) failed: {e}"))?;
        let aumid_w = wide_null(&clean);
        mgr.ActivateApplication(PCWSTR(aumid_w.as_ptr()), PCWSTR::null(), AO_NONE)
            .map_err(|e| format!("ActivateApplication('{clean}') failed: {e}"))
    })
}

/// Validates `aumid` and launches the application natively via Win32 COM
/// `IApplicationActivationManager::ActivateApplication` (zero PowerShell, zero `cmd.exe`).
pub fn launch_start_app_by_aumid(aumid: &str) -> Result<String, String> {
    let clean = validate_aumid(aumid)?;
    let pid = activate_start_app_pid(&clean)?;
    Ok(format!("Activated '{clean}' (pid={pid})"))
}

fn match_running_window(
    windows: &[EnumeratedWindow],
    query_lower: &str,
    aliases: &[&str],
) -> Option<EnumeratedWindow> {
    let mut best: Option<(i32, EnumeratedWindow)> = None;
    for w in windows {
        let proc_lower = w.process_name.to_ascii_lowercase();
        let proc_stem = proc_lower.strip_suffix(".exe").unwrap_or(&proc_lower);
        let mut score = 0;
        if aliases.iter().any(|a| proc_lower == *a) {
            score = score.max(100);
        }
        score = score.max(score_name_match(&w.title, query_lower));
        score = score.max(score_name_match(proc_stem, query_lower));
        score = score.max(score_name_match(&proc_lower, query_lower));
        if score < 60 {
            continue;
        }
        // Prefer visible/minimized over hidden_tray when scores tie.
        let state_bonus = match w.state {
            "visible" | "maximized" => 10,
            "minimized" => 6,
            "cloaked" => 4,
            _ => 0,
        };
        let total = score + state_bonus;
        if best.as_ref().is_none_or(|(bs, _)| total > *bs) {
            best = Some((total, w.clone()));
        }
    }
    best.map(|(_, w)| w)
}

pub(crate) async fn launch_app(a: Value, ctx: &ToolContext) -> Result<Value, String> {
    launch_app_confirmed(a, ctx, true).await
}

pub(crate) async fn launch_app_confirmed(
    a: Value,
    ctx: &ToolContext,
    require_confirm: bool,
) -> Result<Value, String> {
    let app_raw = a["app"]
        .as_str()
        .ok_or("Missing required 'app' parameter")?;
    let args_raw = a["args"].as_str();
    let req = validate_launch_request(app_raw, args_raw)?;
    let focus_if_running = a["focus_if_running"].as_bool().unwrap_or(true);
    let wait_ms = a["wait_ms"].as_u64().unwrap_or(2500).min(8000);

    if require_confirm {
        let detail = match &req {
            LaunchRequest::MsSettingsUri(uri) => format!("Launch Settings URI '{uri}'"),
            LaunchRequest::BuiltinAppUri(uri) => format!("Launch Windows app URI '{uri}'"),
            LaunchRequest::App { name, args } => match args {
                Some(ar) => format!("Launch app '{name}' with args '{ar}'"),
                None => format!("Launch or reveal app '{name}'"),
            },
        };
        if !confirm_desktop(ctx, "desktop_launch_app", &detail).await {
            return Err("Desktop action declined".into());
        }
    }

    // Launching/revealing an app can foreground a window; wait for a brief user-input gap.
    if !crate::input_watch::is_broker_process() {
        if let Err(busy) = crate::input_watch::wait_for_input_gap_async(
            crate::input_watch::InputGapKind::Activate,
        )
        .await
        {
            control::check()?;
            return Err(busy.to_string());
        }
    }

    if require_confirm {
        control::claim("desktop", None, &format!("desktop_launch_app:{app_raw}"))?;
    } else {
        control::check()?;
    }
    let _control_active = ControlActiveGuard::arm();
    let _activity = crate::activity::input();

    let (query_lower, aliases, uwp_uri_hint, direct_uri, direct_uri_via, launch_args) = match &req {
        LaunchRequest::MsSettingsUri(uri) => (
            "settings".to_string(),
            &["systemsettings.exe"][..],
            None,
            Some(uri.clone()),
            "ms_settings_uri",
            None,
        ),
        LaunchRequest::BuiltinAppUri(uri) => {
            let uri_lower = uri.to_ascii_lowercase();
            let (q, al) = SAFE_BUILTIN_APP_URIS
                .iter()
                .find(|(prefix, _, _)| uri_lower.starts_with(prefix))
                .map(|(_, q, al)| ((*q).to_string(), *al))
                .unwrap_or_else(|| (uri_lower, &[][..]));
            (q, al, None, Some(uri.clone()), "builtin_app_uri", None)
        }
        LaunchRequest::App { name, args } => {
            let lower = name.to_ascii_lowercase();
            let (aliases, uri_hint) = known_app_aliases(&lower);
            (
                lower,
                aliases,
                uri_hint,
                None,
                "ms_settings_uri",
                args.clone(),
            )
        }
    };

    // Snapshot windows before any launch so we can detect newly opened windows.
    let (before_windows, _) = enumerate_windows_raw(None, true, true);
    let before_visible_hwnds: HashSet<usize> = before_windows
        .iter()
        .filter(|w| w.state != "hidden_tray")
        .map(|w| w.hwnd_raw)
        .collect();

    // (a) Check running windows (including minimized & hidden_tray) when focus_if_running == true.
    let mut fallback_running_exe: Option<PathBuf> = None;
    if focus_if_running && direct_uri.is_none() {
        if let Some(running) = match_running_window(&before_windows, &query_lower, aliases) {
            if running.state == "hidden_tray" {
                // Prefer safe single-instance exe relaunch BEFORE raw ShowWindow(SW_SHOW) so
                // tray-minimized MFC/Qt/Electron apps open their real window instead of a blank frame.
                let relaunch_wait = wait_ms.min(2500).max(800);
                let relaunch = try_relaunch_hidden_tray_app(
                    running.pid,
                    &running.process_name,
                    &before_visible_hwnds,
                    relaunch_wait,
                )
                .await?;
                if let Some((exe, Some(found))) = relaunch {
                    let found_raw = found.hwnd_raw;
                    if found.elevated && !current_process_elevated() {
                        let data_dir = ctx.data_dir.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            crate::elevated_broker::window_action(
                                &data_dir,
                                found_raw as u64,
                                "focus",
                                None,
                                None,
                                None,
                                None,
                                None,
                                None,
                                false,
                            )
                        })
                        .await;
                    } else {
                        let _ = tokio::task::spawn_blocking(move || {
                            activate_window(HWND(found_raw as *mut _))
                        })
                        .await;
                    }
                    capture::invalidate();
                    let win = register_hwnd(found.hwnd(), ctx)?;
                    let launched_title = window_title(win.handle());
                    crate::input_watch::record_agent_window_action(win.hwnd_u64());
                    crate::input_watch::watch_window(win.hwnd_u64(), &launched_title);
                    return Ok(json!({
                        "success": true,
                        "app": app_raw,
                        "already_running": true,
                        "window_found": true,
                        "launched_via": "single_instance_relaunch",
                        "target": exe,
                        "window_id": win.id,
                        "title": launched_title,
                        "process_name": found.process_name,
                        "pid": found.pid,
                        "state": window_state(win.handle()),
                        "elevated": found.elevated,
                        "rect": window_rect(win.handle()),
                    }));
                }

                // Fallback: try raw ShowWindow + activate_window ONLY if it yields a verified
                // non-empty visible window rect (rejecting blank/0x0 MFC/Afx frames).
                let hwnd_raw = running.hwnd_raw;
                let reveal_ok = tokio::task::spawn_blocking(move || {
                    let h = HWND(hwnd_raw as *mut _);
                    activate_window(h)?;
                    verify_revealed_hidden_window(h)
                })
                .await
                .map_err(|e| e.to_string())?
                .is_ok();
                if reveal_ok {
                    capture::invalidate();
                    let win = register_hwnd(running.hwnd(), ctx)?;
                    let revealed_title = window_title(win.handle());
                    crate::input_watch::record_agent_window_action(win.hwnd_u64());
                    crate::input_watch::watch_window(win.hwnd_u64(), &revealed_title);
                    return Ok(json!({
                        "success": true,
                        "app": app_raw,
                        "already_running": true,
                        "window_found": true,
                        "launched_via": "revealed_tray_window",
                        "window_id": win.id,
                        "title": revealed_title,
                        "process_name": running.process_name,
                        "pid": running.pid,
                        "state": window_state(win.handle()),
                        "elevated": running.elevated,
                        "rect": window_rect(win.handle()),
                    }));
                }

                if let Some((exe, None)) = relaunch {
                    capture::invalidate();
                    let mut out = json!({
                        "success": true,
                        "app": app_raw,
                        "already_running": true,
                        "window_found": false,
                        "launched_via": "single_instance_relaunch",
                        "target": exe,
                        "process_name": running.process_name,
                        "pid": running.pid,
                        "elevated": running.elevated,
                        "note": "App is running hidden in the system tray and did not open a visible window after relaunch. Call desktop_list_windows(include_hidden_tray=true) to inspect tray_icons and click its tray icon directly.",
                    });
                    if running.elevated && !current_process_elevated() {
                        out["note"] = json!(
                            "App is running elevated (Administrator) in the system tray while Gestu is not. Call desktop_list_windows(include_hidden_tray=true) to inspect tray_icons or run Gestu as Administrator."
                        );
                    }
                    return Ok(out);
                }

                if running.elevated && !current_process_elevated() {
                    let win = register_hwnd(running.hwnd(), ctx)?;
                    return Ok(json!({
                        "success": true,
                        "app": app_raw,
                        "already_running": true,
                        "window_found": false,
                        "launched_via": "running_elevated_tray",
                        "window_id": win.id,
                        "title": running.title,
                        "process_name": running.process_name,
                        "pid": running.pid,
                        "state": running.state,
                        "elevated": true,
                        "rect": running.rect,
                        "note": "App is already running elevated (Administrator) in the system tray while Gestu is not. Call desktop_list_windows(include_hidden_tray=true) to inspect tray_icons or run Gestu as Administrator.",
                    }));
                }

                if let Some(p) = process_path_for_pid(running.pid) {
                    let pb = PathBuf::from(p);
                    if pb.is_file() {
                        fallback_running_exe = Some(pb);
                    }
                }
            } else {
                let hwnd_raw = running.hwnd_raw;
                let act_res = if running.elevated && !current_process_elevated() {
                    let data_dir = ctx.data_dir.clone();
                    tokio::task::spawn_blocking(move || {
                        crate::elevated_broker::window_action(
                            &data_dir,
                            hwnd_raw as u64,
                            "focus",
                            None,
                            None,
                            None,
                            None,
                            None,
                            None,
                            false,
                        )
                    })
                    .await
                    .map_err(|e| e.to_string())?
                } else {
                    tokio::task::spawn_blocking(move || activate_window(HWND(hwnd_raw as *mut _)))
                        .await
                        .map_err(|e| e.to_string())?
                };
                if act_res.is_ok() {
                    capture::invalidate();
                    let win = register_hwnd(running.hwnd(), ctx)?;
                    let focused_title = window_title(win.handle());
                    crate::input_watch::record_agent_window_action(win.hwnd_u64());
                    crate::input_watch::watch_window(win.hwnd_u64(), &focused_title);
                    return Ok(json!({
                        "success": true,
                        "app": app_raw,
                        "already_running": true,
                        "window_found": true,
                        "launched_via": "focused_running_window",
                        "window_id": win.id,
                        "title": focused_title,
                        "process_name": running.process_name,
                        "pid": running.pid,
                        "state": window_state(win.handle()),
                        "elevated": running.elevated,
                        "rect": window_rect(win.handle()),
                    }));
                }
                if running.elevated && !current_process_elevated() {
                    let win = register_hwnd(running.hwnd(), ctx)?;
                    return Ok(json!({
                        "success": true,
                        "app": app_raw,
                        "already_running": true,
                        "window_found": false,
                        "launched_via": "running_elevated_window",
                        "window_id": win.id,
                        "title": running.title,
                        "process_name": running.process_name,
                        "pid": running.pid,
                        "state": running.state,
                        "elevated": true,
                        "rect": running.rect,
                        "note": act_res.err().unwrap_or_else(|| "App is already running elevated (Administrator) while Gestu is not. Approve the Windows UAC elevation prompt or run Gestu as Administrator.".into()),
                    }));
                }
            }
        }
    }

    // Resolve and launch via fast deterministic order: (b) -> (c) -> (d) -> (e) -> (f).
    let app_name_owned = match &req {
        LaunchRequest::MsSettingsUri(u) | LaunchRequest::BuiltinAppUri(u) => u.clone(),
        LaunchRequest::App { name, .. } => name.clone(),
    };
    let query_for_launch = query_lower.clone();
    let args_for_launch = launch_args.clone();
    let aliases_vec: Vec<&'static str> = aliases.to_vec();

    let (launched_via, launched_target) = tokio::task::spawn_blocking(move || -> Result<(&'static str, String), String> {
        // (b) ms-settings:/builtin app URI or direct existing file path
        if let Some(uri) = direct_uri {
            shell_execute_open(&uri, None)?;
            return Ok((direct_uri_via, uri));
        }
        let direct_path = Path::new(&app_name_owned);
        if direct_path.is_file() {
            validate_resolved_launch_target(&app_name_owned, args_for_launch.as_deref())?;
            shell_execute_open(&app_name_owned, args_for_launch.as_deref())?;
            return Ok(("direct_path", app_name_owned));
        }
        // Single-instance tray app relaunch fallback from step (a)
        if let Some(exe) = fallback_running_exe {
            let s = exe.display().to_string();
            validate_resolved_launch_target(&s, args_for_launch.as_deref())?;
            shell_execute_open(&s, args_for_launch.as_deref())?;
            return Ok(("single_instance_relaunch", s));
        }
        // (c) Start Menu .lnk scan (ONLY the two Start Menu Programs dirs)
        if let Some(lnk) = scan_start_menu_lnk(&query_for_launch) {
            let s = lnk.display().to_string();
            validate_resolved_launch_target(&s, args_for_launch.as_deref())?;
            shell_execute_open(&s, args_for_launch.as_deref())?;
            return Ok(("start_menu_shortcut", s));
        }
        // (d) Registry App Paths
        if let Some(reg_path) = lookup_app_paths_registry(&app_name_owned, &aliases_vec) {
            let s = reg_path.display().to_string();
            validate_resolved_launch_target(&s, args_for_launch.as_deref())?;
            shell_execute_open(&s, args_for_launch.as_deref())?;
            return Ok(("app_paths_registry", s));
        }
        // (e) PATH / System32 lookup
        if let Some(path_exe) = lookup_on_path(&app_name_owned, &aliases_vec) {
            let s = path_exe.display().to_string();
            validate_resolved_launch_target(&s, args_for_launch.as_deref())?;
            shell_execute_open(&s, args_for_launch.as_deref())?;
            return Ok(("path_lookup", s));
        }
        // (f) Built-in UWP URI hint or native COM StartApps (`FOLDERID_AppsFolder`) activation
        if args_for_launch.is_none()
            && let Some(uri) = uwp_uri_hint
            && shell_execute_open(uri, None).is_ok()
        {
            return Ok(("uwp_uri", uri.to_string()));
        }
        if let Ok(candidates) = discover_start_apps(Some(&query_for_launch), 50, false)
            && let Some(entry) = pick_best_start_app_match(&candidates, &query_for_launch)
        {
            validate_resolved_launch_target(&entry.name, args_for_launch.as_deref())?;
            validate_resolved_launch_target(&entry.aumid, args_for_launch.as_deref())?;
            if let Some(exe) = entry.exe_path.as_deref() {
                validate_resolved_launch_target(exe, args_for_launch.as_deref())?;
            }
            if let Some(ar) = args_for_launch.as_deref() {
                if let Some(exe) = entry.exe_path.as_deref()
                    && Path::new(exe).is_file()
                {
                    shell_execute_open(exe, Some(ar))?;
                    return Ok(("start_apps_exe", exe.to_string()));
                }
                return Err(format!(
                    "Application '{}' (AUMID '{}') is a Windows StartApp that does not support command-line arguments.",
                    entry.name, entry.aumid
                ));
            }
            match launch_start_app_by_aumid(&entry.aumid) {
                Ok(_) => return Ok(("start_apps_aumid", entry.aumid.clone())),
                Err(aumid_err) => {
                    if let Some(exe) = entry.exe_path.as_deref()
                        && Path::new(exe).is_file()
                    {
                        validate_resolved_launch_target(exe, None)?;
                        shell_execute_open(exe, None)?;
                        return Ok(("start_apps_exe", exe.to_string()));
                    }
                    return Err(aumid_err);
                }
            }
        }
        Err(format!(
            "Could not find application '{app_name_owned}' in running windows, Start Menu, App Paths, PATH, or AppsFolder."
        ))
    })
    .await
    .map_err(|e| e.to_string())??;

    // Poll up to wait_ms for the new or revealed window to appear.
    let deadline = tokio::time::Instant::now() + Duration::from_millis(wait_ms);
    let mut appeared: Option<EnumeratedWindow> = None;
    loop {
        control::check()?;
        let (now_windows, _) = enumerate_windows_raw(None, true, false);
        // Priority 1: a newly visible window matching the app name/aliases
        if let Some(matched) = now_windows.iter().find(|w| {
            !before_visible_hwnds.contains(&w.hwnd_raw)
                && match_running_window(std::slice::from_ref(w), &query_lower, aliases).is_some()
        }) {
            appeared = Some(matched.clone());
            break;
        }
        // Priority 2: any newly appeared top-level non-Gestu visible window
        let self_pid = std::process::id();
        if let Some(new_win) = now_windows.iter().find(|w| {
            w.pid != self_pid
                && !before_visible_hwnds.contains(&w.hwnd_raw)
                && w.state != "minimized"
                && w.state != "cloaked"
        }) {
            appeared = Some(new_win.clone());
            break;
        }
        // Priority 3: an existing matching window that became foreground
        let fg_raw = unsafe { GetForegroundWindow().0 as usize };
        if let Some(fg_match) = now_windows.iter().find(|w| {
            w.hwnd_raw == fg_raw
                && match_running_window(std::slice::from_ref(w), &query_lower, aliases).is_some()
        }) {
            appeared = Some(fg_match.clone());
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(75)).await;
    }

    capture::invalidate();
    if let Some(found) = appeared {
        let win = register_hwnd(found.hwnd(), ctx)?;
        crate::input_watch::record_agent_window_action(win.hwnd_u64());
        crate::input_watch::watch_window(win.hwnd_u64(), &found.title);
        Ok(json!({
            "success": true,
            "app": app_raw,
            "already_running": false,
            "window_found": true,
            "launched_via": launched_via,
            "target": launched_target,
            "window_id": win.id,
            "title": found.title,
            "process_name": found.process_name,
            "pid": found.pid,
            "state": found.state,
            "elevated": found.elevated,
            "rect": found.rect,
        }))
    } else {
        Ok(json!({
            "success": true,
            "app": app_raw,
            "already_running": false,
            "window_found": false,
            "launched_via": launched_via,
            "target": launched_target,
            "note": "Launch succeeded, but no matching top-level window appeared within wait_ms. Call desktop_list_windows(include_hidden_tray=true) shortly.",
        }))
    }
}

// --- Cached BFS UI Automation & Target Clicking -----------------------------

fn delta(prev: &Snapshot, next: &Snapshot) -> Option<Value> {
    if prev.truncated
        || next.truncated
        || prev.depth != next.depth
        || prev.limit != next.limit
        || prev.filter_sig != next.filter_sig
    {
        return None;
    }
    let updates: Vec<_> = next
        .controls
        .iter()
        .enumerate()
        .filter(|(i, c)| prev.controls.get(*i) != Some(*c))
        .map(|(i, c)| json!([i, c]))
        .collect();
    if updates.len() * 2 > next.controls.len() {
        return None;
    }
    Some(json!({"since":prev.id,"replace":updates,"length":next.controls.len()}))
}

struct CancelOnDrop(Arc<AtomicBool>);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

pub(crate) fn inspect_ui_tree_local(hwnd: HWND, opts: &UiTreeOptions) -> Value {
    let cancel = AtomicBool::new(false);
    native::inspect_ui_tree_enhanced(hwnd, opts, &cancel)
}

pub async fn read(win: &Window, a: &Value, remember: bool) -> Result<Value, String> {
    let show_diff = a["show_diff"].as_bool().unwrap_or(false);
    read_with_diff(win, a, remember, show_diff).await
}

pub(crate) async fn read_with_diff(
    win: &Window,
    a: &Value,
    remember: bool,
    show_diff: bool,
) -> Result<Value, String> {
    let opts = UiTreeOptions::from_args(a);
    let filter_sig = opts.filter_signature();
    let depth = opts.max_depth;
    let limit = opts.max_elements;
    let elevated = is_pid_elevated(win.pid);
    let use_broker = elevated && !current_process_elevated();

    let mut result = if use_broker {
        let hwnd_raw = win.handle().0 as usize;
        let opts_worker = opts.clone();
        let data_dir = crate::elevated_broker::default_data_dir();
        tokio::task::spawn_blocking(move || {
            crate::elevated_broker::ui_tree(&data_dir, hwnd_raw as u64, &opts_worker)
        })
        .await
        .map_err(|e| e.to_string())??
    } else {
        let w = win.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let _guard = CancelOnDrop(cancel.clone());
        let cancel_worker = cancel.clone();
        let opts_worker = opts.clone();
        let job = tokio::task::spawn_blocking(move || {
            native::inspect_ui_tree_enhanced(w.handle(), &opts_worker, &cancel_worker)
        });
        tokio::time::timeout(Duration::from_millis(2500), job)
            .await
            .map_err(|_| {
                cancel.store(true, Ordering::Release);
                "UI Automation tree read timed out after 2500ms (common right after a modal dialog opens or while the app's UI thread is busy). Use desktop_observe or desktop_screenshot on that window_id instead of retrying desktop_ui_tree.".to_string()
            })?
            .map_err(|e| e.to_string())?
    };
    control::check()?;
    win.check_exists()?;
    let state = window_state(win.handle());
    if result["success"] != true {
        let base = result["error"]
            .as_str()
            .unwrap_or("Tree unavailable")
            .to_string();
        if matches!(state, "minimized" | "hidden_tray" | "cloaked") {
            return Err(format!(
                "Window (window_id='{}') is currently {state} ({base}). Call desktop_window(window_id='{}', action='restore') first, then inspect desktop_ui_tree again.",
                win.id, win.id
            ));
        }
        return Err(base);
    }
    result["window_id"] = json!(win.id);
    result["window_state"] = json!(state);
    if matches!(state, "minimized" | "hidden_tray" | "cloaked") {
        result["note"] = json!(format!(
            "Window is currently {state} (window_id='{}'), so UI Automation controls may be incomplete or offscreen. Call desktop_window(window_id='{}', action='restore') first to interact with its UI.",
            win.id, win.id
        ));
    }
    if elevated {
        result["elevated"] = json!(true);
        if use_broker {
            result["via_elevated_broker"] = json!(true);
        } else if !current_process_elevated()
            && result["controls"].as_array().is_some_and(|c| c.len() <= 3)
            && result.get("note").is_none()
        {
            result["note"] = json!(
                "Target window is running elevated (Administrator) while Gestu is not. Windows UIPI restricts UI Automation access to elevated windows."
            );
        }
    }

    let hwnd_u64 = win.handle().0 as usize as u64;
    let options_fingerprint = format!("d={depth}|l={limit}|{filter_sig}");

    if show_diff {
        result =
            native::compute_or_cache_uia_diff(hwnd_u64, &options_fingerprint, result, true);
        if remember
            && let Some(controls) = result.get("controls").and_then(Value::as_array)
        {
            let next = Snapshot {
                id: token(),
                controls: controls.clone(),
                depth,
                limit,
                filter_sig,
                truncated: result["truncated"] == true,
            };
            let mut entries = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(e) = entries.iter_mut().find(|e| e.window == *win) {
                result["snapshot_id"] = json!(next.id);
                e.snapshot = Some(next);
            }
        }
        return Ok(result);
    }

    if remember {
        result =
            native::compute_or_cache_uia_diff(hwnd_u64, &options_fingerprint, result, false);
        if let Some(controls) = result.get("controls").and_then(Value::as_array) {
            let next = Snapshot {
                id: token(),
                controls: controls.clone(),
                depth,
                limit,
                filter_sig,
                truncated: result["truncated"] == true,
            };
            let mut entries = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(e) = entries.iter_mut().find(|e| e.window == *win) {
                if let Some(prev) = &e.snapshot
                    && a["since"] == prev.id
                    && let Some(diff) = delta(prev, &next)
                {
                    result.as_object_mut().unwrap().remove("controls");
                    result["delta"] = diff;
                }
                result["snapshot_id"] = json!(next.id);
                e.snapshot = Some(next);
            }
        }
    }
    Ok(result)
}

// Match a literal word or phrase, never a partial number inside a different label.
fn matches_label(name: &str, query: &str) -> bool {
    let name = name.to_lowercase();
    let q = query.trim().to_lowercase();
    !q.is_empty()
        && name.match_indices(&q).any(|(i, _)| {
            !name[..i].ends_with(char::is_alphanumeric)
                && !name[i + q.len()..].starts_with(char::is_alphanumeric)
        })
}

fn unique(tree: &Value, target: &str, role: Option<&str>) -> Result<Value, String> {
    let controls = tree["controls"].as_array().ok_or("No controls")?;
    let matches: Vec<&Value> = controls
        .iter()
        .filter(|c| {
            c["enabled"] != false
                && c["type"] != "Window"
                && c["type"] != "Pane"
                && role.is_none_or(|r| {
                    c["type"]
                        .as_str()
                        .is_some_and(|s| s.eq_ignore_ascii_case(r))
                })
                && c["name"].as_str().is_some_and(|s| matches_label(s, target))
        })
        .collect();
    if matches.is_empty() {
        // Spoken labels often include a role. Prefer the literal phrase and
        // only relax it on a miss, restricting the new search to real buttons.
        if role.is_none() {
            if let Some((name, kind)) = target.trim().rsplit_once(' ') {
                if kind.eq_ignore_ascii_case("button") && !name.trim().is_empty() {
                    return unique(tree, name, Some("Button"));
                }
            }
        }
        return Err("No matching enabled control. Inspect desktop_ui_tree with query.".into());
    }
    if matches.len() > 1 {
        // If exactly one match is an exact case-insensitive match, prefer it cleanly.
        let target_trimmed = target.trim();
        let exact: Vec<&Value> = matches
            .iter()
            .copied()
            .filter(|c| {
                c["name"]
                    .as_str()
                    .is_some_and(|s| s.trim().eq_ignore_ascii_case(target_trimmed))
            })
            .collect();
        if exact.len() == 1 {
            return Ok(exact[0].clone());
        }
        let sample: Vec<String> = matches
            .iter()
            .take(5)
            .map(|c| {
                format!(
                    "'{}' ({})",
                    c["name"].as_str().unwrap_or(""),
                    c["type"].as_str().unwrap_or("Control")
                )
            })
            .collect();
        return Err(format!(
            "Ambiguous control ({} matches: {}). Specify its full label or role.",
            matches.len(),
            sample.join(", ")
        ));
    }
    Ok(matches[0].clone())
}

pub(crate) async fn refresh_point(win: &Window, a: &Value) -> Result<(i32, i32), String> {
    let target_label = a["target"].as_str().ok_or("Expected target label")?;
    let role = a["role"].as_str();
    // Use filtered BFS search so large control trees (Task Manager, Electron, browsers)
    // find the requested control cleanly without failing on unrelated rows.
    let search_query = if role.is_none() {
        target_label
            .trim()
            .rsplit_once(' ')
            .filter(|(name, kind)| kind.eq_ignore_ascii_case("button") && !name.trim().is_empty())
            .map(|(name, _)| name.trim())
            .unwrap_or(target_label.trim())
    } else {
        target_label.trim()
    };
    let mut query_args = json!({
        "max_depth": 14,
        "max_elements": 200,
        "query": search_query,
        "interactive_only": false,
        "include_offscreen": false,
    });
    if let Some(r) = role {
        query_args["control_types"] = json!([r]);
    }
    let tree = read(win, &query_args, false).await?;
    let c = unique(&tree, target_label, role)?;
    let coord = |k: &str| {
        c[k].as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .ok_or("No current click position")
    };
    Ok((coord("click_x")?, coord("click_y")?))
}

pub async fn click(mut a: Value, ctx: &ToolContext) -> Result<Value, String> {
    if (a.get("target").is_some() || a.get("expect_text").is_some())
        && !ctx.settings.is_tool_enabled("desktop_ui_tree", true)
    {
        return Err("UI inspection disabled".into());
    }
    let is_bg = a["background"] == true;
    let explicit_window = a.get("window_id").is_some()
        || a.get("window_title").is_some()
        || a.get("process_name").is_some();
    let reveal = a["reveal"].as_bool().unwrap_or(explicit_window && !is_bg);
    let win = if is_bg || reveal {
        select_any(&a, ctx)?
    } else {
        select(&a, ctx)?
    };
    if a.get("target").is_some() {
        if a.get("frame_id").is_some()
            || a.get("mark").is_some()
            || a.get("x").is_some()
            || a.get("y").is_some()
            || a["coord_space"] == "screenshot"
            || a["coord_space"] == "normalized"
            || a["current_position"] == true
        {
            return Err("Use a target label or coordinates separately".into());
        }
        // Only resolve UIA coordinates pre-approval when the window is currently visible & restored;
        // if it's minimized/hidden and reveal==true, input::run_bound restores it after approval
        // and resolves the target point then.
        if win.is_visible_and_restored() {
            let (x, y) = refresh_point(&win, &a).await?;
            a["x"] = json!(x);
            a["y"] = json!(y);
        }
    }
    let expect = if a.get("expect_text").is_some() {
        Some(
            a["expect_text"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or("Invalid expected text")?
                .to_owned(),
        )
    } else {
        None
    };
    let wait = a["timeout_ms"].as_u64().unwrap_or(1200).min(10000);
    let mut out = input::run_bound("desktop_click", a, ctx, Some(&win)).await?;
    out["window_id"] = json!(win.id);
    if let Some(text) = expect {
        verify(&mut out, &win, &text, wait).await;
    }
    Ok(out)
}

pub async fn verify(out: &mut Value, w: &Window, text: &str, ms: u64) {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(ms.max(100));
    let query_args = json!({
        "max_depth": 14,
        "max_elements": 80,
        "query": text,
        "interactive_only": false,
        "include_offscreen": true,
    });
    let text_lower = text.to_lowercase();
    let verified = tokio::time::timeout_at(deadline, async {
        loop {
            let Ok(tree) = read(w, &query_args, false).await else {
                return false;
            };
            if tree["controls"].as_array().is_some_and(|list| {
                list.iter().any(|c| {
                    ["name", "value"].iter().any(|k| {
                        c[*k]
                            .as_str()
                            .is_some_and(|s| s.to_lowercase().contains(&text_lower))
                    })
                })
            }) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(75)).await;
        }
    })
    .await
    .unwrap_or(false);
    if verified {
        out["verification"] = json!("expected_text_found")
    } else {
        out["success"] = json!(false);
        out["verification"] = json!("condition_unconfirmed");
        out["error"] =
            json!("Action sent. Expected window text unconfirmed. Inspect before repeating.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(rows: Vec<Value>) -> Snapshot {
        Snapshot {
            id: "base".into(),
            controls: rows,
            depth: 6,
            limit: 80,
            filter_sig: "default".into(),
            truncated: false,
        }
    }

    #[test]
    fn patches_apply_to_exact_base_including_deletions() {
        let a = snapshot(vec![json!(1), json!(2), json!(3)]);
        let mut b = snapshot(vec![json!(1), json!(4)]);
        assert_eq!(
            delta(&a, &b),
            Some(json!({"since":"base","replace":[[1,4]],"length":2}))
        );
        assert_eq!(delta(&a, &a).unwrap()["replace"], json!([]));
        b.truncated = true;
        assert!(delta(&a, &b).is_none());
        b.truncated = false;
        b.limit = 20;
        assert!(delta(&a, &b).is_none());
        b.limit = 80;
        b.filter_sig = "query=foo".into();
        assert!(delta(&a, &b).is_none());
        assert!(delta(&a, &snapshot(vec![json!(4), json!(5)])).is_none());
    }

    #[test]
    fn spoken_button_role_respects_literal_labels_and_ambiguity() {
        let mut t = json!({"controls":[
            {"type":"Button","name":"Send 217","enabled":true},
            {"type":"Text","name":"Send","enabled":true},
            {"type":"Text","name":"Refresh","enabled":true}
        ]});
        assert_eq!(unique(&t, "send Button", None).unwrap()["name"], "Send 217");
        assert!(unique(&t, "refresh button", None).is_err());
        assert!(unique(&t, "send button", Some("Text")).is_err());
        t["controls"][2] = json!({"type":"Button","name":"Send 222","enabled":true});
        assert!(unique(&t, "send button", None).is_err());
        t["controls"][2]["name"] = json!("Send Button");
        assert_eq!(
            unique(&t, "send button", None).unwrap()["name"],
            "Send Button"
        );
    }

    #[test]
    fn local_resolution_needs_unambiguous_complete_word_and_allows_large_trees() {
        let mut t = json!({"controls":[
            {"type":"Button","name":"Go 174","enabled":true},
            {"type":"Button","name":"Go 1742","enabled":true},
            {"type":"Text","name":"Go 174","enabled":true},
            {"type":"Button","name":"Go 174","enabled":false}
        ]});
        assert_eq!(unique(&t, "174", Some("button")).unwrap()["name"], "Go 174");
        for label in ["Go", "17", "174", ""] {
            assert!(unique(&t, label, None).is_err());
        }
        // Filtered BFS search no longer hard-fails solely because truncated == true.
        t["truncated"] = json!(true);
        assert_eq!(unique(&t, "1742", None).unwrap()["name"], "Go 1742");
        assert!(matches_label("Grün • 591", "GRÜN"));
    }

    #[test]
    fn snap_rect_computes_exact_work_area_quadrants_and_center() {
        let work = [100, 40, 1800, 1000];
        let cur = [200, 100, 900, 600];
        assert_eq!(
            compute_snap_rect(work, cur, "left").unwrap(),
            [100, 40, 900, 1000]
        );
        assert_eq!(
            compute_snap_rect(work, cur, "right").unwrap(),
            [1000, 40, 900, 1000]
        );
        assert_eq!(
            compute_snap_rect(work, cur, "top_left").unwrap(),
            [100, 40, 900, 500]
        );
        assert_eq!(
            compute_snap_rect(work, cur, "top_right").unwrap(),
            [1000, 40, 900, 500]
        );
        assert_eq!(
            compute_snap_rect(work, cur, "bottom_left").unwrap(),
            [100, 540, 900, 500]
        );
        assert_eq!(
            compute_snap_rect(work, cur, "bottom_right").unwrap(),
            [1000, 540, 900, 500]
        );
        assert_eq!(
            compute_snap_rect(work, cur, "center").unwrap(),
            [550, 240, 900, 600]
        );
        // Negative secondary monitor origin works cleanly too.
        assert_eq!(
            compute_snap_rect([-1920, 0, 1920, 1040], [0, 0, 800, 600], "right").unwrap(),
            [-960, 0, 960, 1040]
        );
        assert!(compute_snap_rect(work, cur, "diagonal").is_err());
    }

    #[test]
    fn monitor_index_picks_greatest_overlap() {
        let mons = vec![
            MonitorRect {
                index: 0,
                primary: true,
                rect: [0, 0, 1920, 1080],
                work_rect: [0, 0, 1920, 1040],
            },
            MonitorRect {
                index: 1,
                primary: false,
                rect: [1920, 0, 1920, 1080],
                work_rect: [1920, 0, 1920, 1040],
            },
        ];
        assert_eq!(monitor_index_for_rect(&mons, [100, 100, 800, 600]), 0);
        assert_eq!(monitor_index_for_rect(&mons, [1800, 100, 800, 600]), 1);
        assert_eq!(monitor_index_for_rect(&mons, [2000, 200, 500, 400]), 1);
    }

    #[test]
    fn launch_request_validation_blocks_injection_and_allows_safe_apps_and_settings() {
        assert_eq!(
            validate_launch_request("ms-settings:display", None).unwrap(),
            LaunchRequest::MsSettingsUri("ms-settings:display".into())
        );
        assert_eq!(
            validate_launch_request("MSI Afterburner", None).unwrap(),
            LaunchRequest::App {
                name: "MSI Afterburner".into(),
                args: None
            }
        );
        assert_eq!(
            validate_launch_request(r"C:\Windows\System32\notepad.exe", Some("notes.txt")).unwrap(),
            LaunchRequest::App {
                name: r"C:\Windows\System32\notepad.exe".into(),
                args: Some("notes.txt".into())
            }
        );
        // Shell metacharacters & injection attempts must be rejected.
        for bad in [
            "",
            "notepad.exe & calc.exe",
            "notepad.exe; whoami",
            "notepad.exe | more",
            "$(whoami)",
            "`calc`",
            "http://example.com",
            "file:///C:/Windows/win.ini",
            "javascript:alert(1)",
            "ms-settings:display/../../evil",
            "ms-settings:display;whoami",
        ] {
            assert!(
                validate_launch_request(bad, None).is_err(),
                "expected '{bad}' to be rejected"
            );
        }
        assert!(validate_launch_request("ms-settings:sound", Some("extra")).is_err());
        assert!(validate_launch_request("notepad", Some("foo & calc")).is_err());
        assert!(validate_launch_request("cmd.exe", Some("/c whoami")).is_err());
        assert!(validate_launch_request("powershell", Some("-Command ls")).is_err());

        // UNC paths, NTFS ADS extra colons, script/batch files, and friendly shell names with args.
        for bad_path in [
            r"\\server\share\evil.exe",
            "//server/share/evil.exe",
            r"\\?\C:\Windows\System32\notepad.exe",
            r"C:\Windows\System32\notepad.exe:evil",
            r"C:\Tools:ads\app.exe",
            r"C:\Temp\run.bat",
            r"C:\Temp\run.CMD",
            r"C:\Temp\script.ps1",
            r"C:\Temp\payload.vbs",
            r"C:\Temp\payload.vbe",
            r"C:\Temp\payload.js",
            r"C:\Temp\payload.jse",
            r"C:\Temp\payload.hta",
            r"C:\Temp\payload.wsf",
            r"C:\Temp\payload.wsh",
        ] {
            assert!(
                validate_launch_request(bad_path, None).is_err(),
                "expected '{bad_path}' to be rejected"
            );
        }

        for shell_name in [
            "Command Prompt",
            "Windows PowerShell",
            "Windows PowerShell (x86)",
            "Windows Terminal",
            "terminal",
            "wt",
            "wsl",
            "bash",
        ] {
            assert!(
                validate_launch_request(shell_name, Some("/c whoami")).is_err(),
                "expected shell host '{shell_name}' with args to be rejected"
            );
            assert!(
                validate_launch_request(shell_name, None).is_ok(),
                "expected opening '{shell_name}' without args to remain allowed"
            );
        }

        // Re-validation on resolved Start Menu / App Paths / PATH targets catches shell hosts & scripts.
        assert!(
            validate_resolved_launch_target(
                r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\System Tools\Command Prompt.lnk",
                Some("/c whoami")
            )
            .is_err()
        );
        assert!(
            validate_resolved_launch_target(
                r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Windows PowerShell\Windows PowerShell.lnk",
                Some("-Command whoami")
            )
            .is_err()
        );
        assert!(
            validate_resolved_launch_target(r"C:\Windows\System32\cmd.exe", Some("/k dir"))
                .is_err()
        );
        assert!(validate_resolved_launch_target(r"C:\Temp\helper.ps1", None).is_err());
        assert!(validate_resolved_launch_target(r"\\evil\share\tool.exe", None).is_err());
        assert!(
            validate_resolved_launch_target(r"C:\Windows\System32\notepad.exe", Some("readme.txt"))
                .is_ok()
        );

        // Built-in Windows app URI schemes are allowed without extra args and validated cleanly.
        for uri in [
            "calculator:",
            "ms-photos:",
            "ms-windows-store:",
            "ms-windows-store://home",
            "ms-clock:",
            "ms-screenclip:",
            "ms-paint:",
        ] {
            assert_eq!(
                validate_launch_request(uri, None).unwrap(),
                LaunchRequest::BuiltinAppUri(uri.into()),
                "expected '{uri}' to be accepted"
            );
            assert!(
                validate_launch_request(uri, Some("extra")).is_err(),
                "expected '{uri}' with args to be rejected"
            );
        }
        assert!(validate_launch_request("ms-photos:../evil", None).is_err());
        assert!(validate_launch_request("ms-clock:foo?bar=1", None).is_err());
    }

    #[test]
    fn dwm_border_compensation_aligns_side_by_side_windows_flush() {
        // Typical Windows 10/11 7px left/right/bottom invisible border around a 960x1040 visible window.
        let win_rect = [93, 40, 974, 1047];
        let ext_rect = [100, 40, 960, 1040];
        let insets = dwm_frame_insets_from_rects(win_rect, ext_rect);
        assert_eq!(insets, [7, 0, 7, 7]);

        let left_snap = compensate_dwm_rect([0, 0, 960, 1040], insets);
        assert_eq!(left_snap, [-7, 0, 974, 1047]);
        let right_snap = compensate_dwm_rect([960, 0, 960, 1040], insets);
        assert_eq!(right_snap, [953, 0, 974, 1047]);

        // Visible right edge of left window == visible left edge of right window (0px gap!).
        let left_visible_right = left_snap[0] + left_snap[2] - insets[2];
        let right_visible_left = right_snap[0] + insets[0];
        assert_eq!(left_visible_right, 960);
        assert_eq!(right_visible_left, 960);

        // Bogus / negative / excessive insets safely fall back to zero.
        assert_eq!(
            dwm_frame_insets_from_rects([0, 0, 500, 500], [-5, 0, 510, 500]),
            [0, 0, 0, 0]
        );
        assert_eq!(
            dwm_frame_insets_from_rects([0, 0, 500, 500], [50, 0, 400, 500]),
            [0, 0, 0, 0]
        );
    }

    #[test]
    fn overlay_style_and_tray_control_classification_and_rect_guards_work() {
        assert!(is_noactivate_overlay_style(
            WS_EX_NOACTIVATE.0 | WS_EX_TOPMOST.0
        ));
        assert!(!is_noactivate_overlay_style(WS_EX_APPWINDOW.0));

        assert!(!has_meaningful_window_rect([0, 0, 0, 0]));
        assert!(!has_meaningful_window_rect([100, 100, 32, 20]));
        assert!(has_meaningful_window_rect([100, 100, 400, 300]));

        // Taskbar app icons must NOT pollute tray_icons.
        assert_eq!(
            classify_tray_control("Google Chrome", "Appid: Chrome", "", "Button", false, false),
            None
        );
        assert_eq!(
            classify_tray_control("Start", "StartButton", "", "Button", false, false),
            None
        );
        // Overflow chevron is surfaced cleanly.
        assert_eq!(
            classify_tray_control(
                "Show Hidden Icons",
                "SystemTrayIcon",
                "SystemTray.NormalButton",
                "Button",
                false,
                false
            ),
            Some("overflow_chevron")
        );
        // Localized Win10/ExplorerPatcher chevron (control ID 1502 inside TrayNotifyWnd) works too.
        assert_eq!(
            classify_tray_control(
                "Infobereich-Chevron",
                "1502",
                "Button",
                "Button",
                true,
                false
            ),
            Some("overflow_chevron")
        );
        // Win11 XAML notification item and Win10 TrayNotifyWnd button are surfaced.
        assert_eq!(
            classify_tray_control(
                "MSI Afterburner",
                "NotifyItemIcon",
                "",
                "Button",
                false,
                false
            ),
            Some("taskbar")
        );
        assert_eq!(
            classify_tray_control("Discord", "", "", "Button", true, false),
            Some("taskbar")
        );
        // Open overflow popup buttons are surfaced with location="overflow".
        assert_eq!(
            classify_tray_control("Steam", "", "", "Button", true, true),
            Some("overflow")
        );
    }

    #[test]
    fn multi_term_pipe_and_comma_or_query_matches_titles_and_processes() {
        let pipe_terms = parse_window_query_terms(Some("afterburner | Task Manager | riva || "));
        assert_eq!(pipe_terms, vec!["afterburner", "task manager", "riva"]);
        assert!(matches_window_query("MSI Afterburner", "MSIAfterburner.exe", &pipe_terms));
        assert!(matches_window_query("Task Manager", "Taskmgr.exe", &pipe_terms));
        assert!(matches_window_query("Overlay", "RTSS_RivaTuner.exe", &pipe_terms));
        assert!(!matches_window_query("Notepad", "notepad.exe", &pipe_terms));

        let comma_terms = parse_window_query_terms(Some("notepad, code, , calc"));
        assert_eq!(comma_terms, vec!["notepad", "code", "calc"]);
        assert!(matches_window_query("Untitled", "Notepad.exe", &comma_terms));
        assert!(matches_window_query("main.rs", "Code.exe", &comma_terms));
        assert!(matches_window_query("Calculator", "CalculatorApp.exe", &comma_terms));
        assert!(!matches_window_query("Spotify", "Spotify.exe", &comma_terms));

        // Empty / whitespace / delimiter-only queries match everything.
        assert!(parse_window_query_terms(None).is_empty());
        assert!(parse_window_query_terms(Some(" | , ")).is_empty());
        assert!(matches_window_query("Anything", "app.exe", &[]));
    }

    #[test]
    fn show_background_and_restore_background_action_parsing_works() {
        assert_eq!(normalize_window_action("show_background").unwrap(), "show_background");
        assert_eq!(
            normalize_window_action("RESTORE_BACKGROUND").unwrap(),
            "show_background"
        );
        assert_eq!(normalize_window_action("  focus ").unwrap(), "focus");
        assert_eq!(normalize_window_action("restore").unwrap(), "restore");
        assert_eq!(normalize_window_action("minimize").unwrap(), "minimize");
        assert_eq!(normalize_window_action("maximize").unwrap(), "maximize");
        assert_eq!(normalize_window_action("move_resize").unwrap(), "move_resize");
        assert_eq!(normalize_window_action("snap").unwrap(), "snap");
        assert_eq!(normalize_window_action("close").unwrap(), "close");

        let err = normalize_window_action("teleport").unwrap_err();
        assert!(err.contains("Unknown desktop_window action"));
    }

    #[test]
    fn aumid_safety_validation_allows_real_aumids_and_blocks_injection() {
        for ok in [
            "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
            "windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel",
            "SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify",
            r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\notepad.exe",
            r"C:\Program Files\App\tool.exe",
            "Chrome",
            "com.squirrel.Discord.Discord",
        ] {
            assert!(
                validate_aumid(ok).is_ok(),
                "expected valid AUMID '{ok}' to pass"
            );
        }

        for bad in [
            "",
            "   ",
            "App\0Evil",
            "App\nwhoami",
            "App;whoami",
            "App & calc",
            "App | more",
            "$(whoami)",
            "`calc`",
            "App\"quote",
            "App'quote",
            r"\\server\share\evil.exe",
            "//server/share/evil.exe",
            r"..\evil.exe",
            r"C:\Apps\..\evil.exe",
            "shell:AppsFolder\\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
            "http://example.com",
            r"C:\Windows\notepad.exe:evil_ads",
            r"C:\Temp\run.ps1",
            r"C:\Temp\run.bat",
            r"C:\Temp\run.cmd",
        ] {
            assert!(
                validate_aumid(bad).is_err(),
                "expected malicious/invalid AUMID '{bad}' to be rejected"
            );
        }
    }

    #[test]
    fn start_apps_filtering_running_crossref_and_sorting_work() {
        let catalog = vec![
            StartAppEntry {
                name: "Calculator Plus".into(),
                aumid: "Vendor.CalcPlus_123!App".into(),
                exe_path: Some(r"C:\Apps\CalcPlus\calcplus.exe".into()),
                is_running: false,
            },
            StartAppEntry {
                name: "Calculator".into(),
                aumid: "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into(),
                exe_path: None,
                is_running: false,
            },
            StartAppEntry {
                name: "Spotify".into(),
                aumid: "SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify".into(),
                exe_path: Some(r"C:\Users\me\AppData\Roaming\Spotify\Spotify.exe".into()),
                is_running: false,
            },
            StartAppEntry {
                name: "Uninstall Spotify".into(),
                aumid: "Spotify.Uninstaller".into(),
                exe_path: Some(r"C:\Users\me\AppData\Roaming\Spotify\unins000.exe".into()),
                is_running: false,
            },
            StartAppEntry {
                name: "Notepad".into(),
                aumid: r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\notepad.exe".into(),
                exe_path: Some(r"C:\Windows\System32\notepad.exe".into()),
                is_running: false,
            },
        ];

        let running = vec![
            RunningWindowSnapshot {
                title: "Spotify Free".into(),
                process_name: "Spotify.exe".into(),
                exe_path: Some(r"C:\Users\me\AppData\Roaming\Spotify\Spotify.exe".into()),
            },
            RunningWindowSnapshot {
                title: "Calculator".into(),
                process_name: "CalculatorApp.exe".into(),
                exe_path: None,
            },
        ];

        // Empty query returns all apps with running apps sorted first.
        let all = filter_and_rank_start_apps(&catalog, &running, None, 10);
        assert_eq!(all.len(), 5);
        assert!(all[0].is_running);
        assert!(all[1].is_running);
        assert!(!all[2].is_running);
        assert_eq!(all[0].name, "Calculator");
        assert_eq!(all[1].name, "Spotify");

        // Substring query matches name/aumid/exe_path, ranks running + exact/prefix first.
        let calc = filter_and_rank_start_apps(&catalog, &running, Some("calc"), 10);
        assert_eq!(calc.len(), 2);
        assert_eq!(calc[0].name, "Calculator");
        assert!(calc[0].is_running);
        assert_eq!(calc[1].name, "Calculator Plus");
        assert!(!calc[1].is_running);

        // Matching by AUMID substring works too.
        let by_aumid = filter_and_rank_start_apps(&catalog, &running, Some("8wekyb3d8bbwe"), 10);
        assert_eq!(by_aumid.len(), 1);
        assert_eq!(by_aumid[0].name, "Calculator");

        // max_matches cap is honored.
        let capped = filter_and_rank_start_apps(&catalog, &running, None, 2);
        assert_eq!(capped.len(), 2);

        // Launch fallback picker deprioritizes Uninstall entries.
        let best_spotify = pick_best_start_app_match(&catalog, "spotify").unwrap();
        assert_eq!(best_spotify.name, "Spotify");
    }

    #[test]
    fn discover_start_apps_live_com_smoke_test() {
        let first = discover_start_apps(None, 25, true).expect("native COM AppsFolder enum");
        assert!(
            !first.is_empty(),
            "expected at least one app from FOLDERID_AppsFolder"
        );
        assert!(first.len() <= 25);
        for entry in &first {
            assert!(!entry.name.is_empty());
            assert!(!entry.aumid.is_empty());
        }
        // Second call exercises the 60s TTL cache cleanly.
        let cached = discover_start_apps(None, 10, false).expect("cached StartApps");
        assert!(!cached.is_empty());
        assert!(cached.len() <= 10);
    }

    #[test]
    fn diff_pid_windows_detects_modal_popups_target_close_parent_fallback_and_unchanged() {
        let main_win = PidWindowSummary {
            hwnd_u64: 0x1001,
            window_id: "w-main".into(),
            title: "OBS 31.0 - Profile: Streaming".into(),
            process_name: "obs64.exe".into(),
            rect: [0, 0, 1920, 1080],
        };
        let modal_dialog = PidWindowSummary {
            hwnd_u64: 0x2002,
            window_id: "w-modal".into(),
            title: "Rename Profile".into(),
            process_name: "obs64.exe".into(),
            rect: [600, 400, 420, 160],
        };
        let popup_menu = PidWindowSummary {
            hwnd_u64: 0x3003,
            window_id: "w-menu".into(),
            title: String::new(),
            process_name: "obs64.exe".into(),
            rect: [120, 40, 200, 260],
        };

        // 1. Unchanged window set produces empty diff.
        let unchanged = diff_pid_windows(
            std::slice::from_ref(&main_win),
            std::slice::from_ref(&main_win),
            main_win.hwnd_u64,
        );
        assert!(unchanged.new_windows.is_empty());
        assert!(!unchanged.target_closed);
        assert!(unchanged.fallback_window.is_none());

        // 2. New modal dialog opened on top of main window.
        let opened = diff_pid_windows(
            std::slice::from_ref(&main_win),
            &[modal_dialog.clone(), main_win.clone()],
            main_win.hwnd_u64,
        );
        assert_eq!(opened.new_windows, vec![modal_dialog.clone()]);
        assert!(!opened.target_closed);
        assert!(opened.fallback_window.is_none());

        // 3. Target modal dialog closed -> target_closed=true & fallback picks titled parent window
        //    even if an untitled popup is also present.
        let closed = diff_pid_windows(
            &[modal_dialog.clone(), main_win.clone()],
            &[popup_menu.clone(), main_win.clone()],
            modal_dialog.hwnd_u64,
        );
        assert_eq!(closed.new_windows, vec![popup_menu]);
        assert!(closed.target_closed);
        assert_eq!(closed.fallback_window, Some(main_win.clone()));

        // 4. Target closed with no remaining windows for that PID -> fallback_window is None.
        let all_closed = diff_pid_windows(&[modal_dialog.clone()], &[], modal_dialog.hwnd_u64);
        assert!(all_closed.new_windows.is_empty());
        assert!(all_closed.target_closed);
        assert!(all_closed.fallback_window.is_none());

        // 5. attach_pid_window_diff populates JSON fields cleanly.
        let ctx = crate::tests::test_context(
            gestu_storage::settings::AppSettings::new(Arc::new(
                gestu_crypto::InMemorySettings::new(),
            )),
            std::env::temp_dir(),
        );
        let mut out_open = json!({"success": true});
        attach_pid_window_diff(&mut out_open, &opened, &ctx);
        assert_eq!(out_open["new_windows"][0]["window_id"], "w-modal");
        assert_eq!(out_open["new_windows"][0]["title"], "Rename Profile");
        assert_eq!(out_open["new_windows"][0]["process_name"], "obs64.exe");
        assert!(out_open.get("window_closed").is_none());

        let mut out_close = json!({"success": true});
        attach_pid_window_diff(&mut out_close, &closed, &ctx);
        assert_eq!(out_close["window_closed"], true);
        assert_eq!(out_close["parent_window"]["window_id"], "w-main");
        assert_eq!(
            out_close["parent_window"]["title"],
            "OBS 31.0 - Profile: Streaming"
        );
    }

    #[tokio::test]
    async fn rejects_unknown_ids_instead_of_switching_to_foreground() {
        let ctx = crate::tests::test_context(
            gestu_storage::settings::AppSettings::new(Arc::new(
                gestu_crypto::InMemorySettings::new(),
            )),
            std::env::temp_dir(),
        );
        assert!(select(&json!({"window_id":"unknown"}), &ctx).is_err());
        assert!(select(&json!({"window_title":"","window_id":"unknown"}), &ctx).is_err());
        assert!(select(&json!({"process_name":""}), &ctx).is_err());
        assert!(
            select_any(
                &json!({"window_id":"unknown","process_name":"notepad"}),
                &ctx
            )
            .is_err()
        );
    }

    #[tokio::test]
    #[ignore = "requires the isolated Gestu window fixture"]
    async fn window_fixture() {
        use crate::control;
        use windows::Win32::UI::WindowsAndMessaging::*;
        let title = std::env::var("GESTU_WINDOW_FIXTURE").unwrap();
        assert!(title.starts_with("GestuFixture-"));
        let settings = gestu_storage::settings::AppSettings::new(Arc::new(
            gestu_crypto::InMemorySettings::new(),
        ));
        let dir = std::env::temp_dir().join(token());
        let ctx = crate::tests::test_context(settings, dir.clone());
        let tree = DesktopUiTreeTool
            .execute(json!({"window_title":title}), &ctx)
            .await;
        let id = tree["window_id"].as_str().expect("fixture window");
        let win = select(&json!({"window_id":id}), &ctx).unwrap();
        assert_eq!(
            win.pid,
            std::env::var("GESTU_WINDOW_FIXTURE_PID")
                .unwrap()
                .parse::<u32>()
                .unwrap()
        );
        let w = win.handle();
        let button = unique(&tree, "Send", Some("Button")).unwrap();
        let x = button["click_x"].as_i64().unwrap() as i32;
        let y = button["click_y"].as_i64().unwrap() as i32;
        assert!(!win.contains((x, y)), "fixture should be occluded");
        let cursor = || unsafe {
            let mut p = POINT::default();
            GetCursorPos(&mut p).unwrap();
            (p.x, p.y)
        };
        let before = cursor();
        let fg = unsafe { GetForegroundWindow() };
        assert_ne!(fg, w);
        let v = native::NativeAction
            .execute(
                json!({"window_id":id,"name":"Send","action":"invoke","expect_text":"Count 1"}),
                &ctx,
            )
            .await;
        assert_eq!(v["verification"], "expected_text_found", "{v}");
        assert_eq!(fg, unsafe { GetForegroundWindow() });
        assert_eq!(before, cursor());
        let changed = DesktopUiTreeTool
            .execute(json!({"window_id":id,"since":tree["snapshot_id"]}), &ctx)
            .await;
        assert_eq!(
            changed["delta"]["replace"].as_array().unwrap().len(),
            1,
            "{changed}"
        );
        assert!(changed["controls"].is_null());
        let again = DesktopUiTreeTool
            .execute(json!({"window_id":id,"since":tree["snapshot_id"]}), &ctx)
            .await;
        assert!(again["controls"].is_array());
        println!(
            "Verified covered button via {}, stationary cursor and foreground, delta {} vs full {} bytes",
            v["delivery"],
            changed.to_string().len(),
            again.to_string().len()
        );
        let img = capture::shot(&json!({"window_id":id}), &ctx).await.unwrap();
        assert_eq!(img["backend"], "wgc-window");
        let f = control::Frame::latest("desktop", "").unwrap();
        let (sx, sy) = f.scale();
        let px = (x as f64 - f.source[0]) / sx;
        let py = (y as f64 - f.source[1]) / sy;
        let path = img["path"].as_str().unwrap();
        let screenshot = image::open(path).unwrap().to_rgb8();
        let pixel = screenshot.get_pixel(px as u32 + 35, py as u32);
        assert!(
            pixel[1] > 120 && pixel[0] < 100,
            "expected the green button, got {pixel:?}"
        );
        std::fs::remove_file(path).unwrap();
        let mut r = RECT::default();
        unsafe {
            GetWindowRect(w, &mut r).unwrap();
            SetWindowPos(
                w,
                None,
                r.left + 500,
                r.top + 25,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .unwrap();
        }
        let moved = control::Frame::latest("desktop", "").unwrap();
        assert_eq!(
            moved.map(px, py).unwrap(),
            ((x + 500) as f64, (y + 25) as f64)
        );
        let crop=capture::shot(&json!({"window_id":id,"x":px-50.0,"y":py-20.0,"width":100,"height":40,"coord_space":"screenshot","zoom":2}),&ctx).await.unwrap();
        std::fs::remove_file(crop["path"].as_str().unwrap()).unwrap();
        assert_eq!(crop["width"], 200);
        let out=DesktopClickTool.execute(json!({"x":100,"y":40,"coord_space":"screenshot","window_id":id,"expect_text":"Count 2"}),&ctx).await;
        assert_eq!(out["verification"], "expected_text_found", "{out}");
        unsafe {
            SetWindowPos(
                w,
                None,
                0,
                0,
                500,
                400,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .unwrap();
        }
        assert!(control::Frame::latest("desktop", "").is_err());
        println!(
            "Verified capture through occlusion, moved frame, crop click, expected text and resize invalidation"
        );
        let _ = std::fs::remove_dir(dir.join("screenshots"));
        let _ = std::fs::remove_dir(dir);
    }
}
