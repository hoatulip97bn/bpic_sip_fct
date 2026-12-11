//! Native Win32 window for the MCU monitor — `user32`/`gdi32` via inline
//! FFI, no GUI crate (same dependency-free philosophy as `hal::windows`;
//! also keeps the gnullvm toolchain build fast and guaranteed).
//!
//! One window, one poller thread. The wndproc is called from C, so the app
//! state lives in a single leaked box reachable through the `APP` static;
//! it is set once before `CreateWindowExW` and the message loop runs on the
//! calling thread only, so there is exactly one writer.

use std::ffi::c_void;
use std::fs;
use std::mem::{size_of, zeroed};
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use bpic_gui::config::{self, DeviceConfig};
use bpic_gui::poll::{State, Sweep};

// --- FFI types (windef.h / winuser.h) ---
type Handle = *mut c_void;
type HINST = Handle;
type HWND = Handle;
type HDC = Handle;
type HGDIOBJ = Handle;
type HBRUSH = Handle;
type HFONT = Handle;
type WPARAM = usize;
type LPARAM = isize;
type LRESULT = isize;
type BOOL = i32;

#[repr(C)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
struct Msg {
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    time: u32,
    pt: Point,
    lprivate: u32,
}

#[repr(C)]
struct PaintStruct {
    hdc: HDC,
    erase: BOOL,
    rect: Rect,
    restore: BOOL,
    inc_update: BOOL,
    reserved: [u8; 32],
}

#[repr(C)]
struct WndClassExW {
    cb_size: u32,
    style: u32,
    wnd_proc: extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
    cls_extra: i32,
    wnd_extra: i32,
    h_instance: HINST,
    h_icon: Handle,
    h_cursor: Handle,
    h_br_background: Handle,
    l_menu_name: *const u16,
    l_class_name: *const u16,
    h_icon_sm: Handle,
}

#[link(name = "user32")]
#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> HINST;
    fn RegisterClassExW(cls: *const WndClassExW) -> u16;
    fn CreateWindowExW(
        ex: u32,
        class: *const u16,
        title: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: HWND,
        menu: Handle,
        inst: HINST,
        param: Handle,
    ) -> HWND;
    fn DestroyWindow(hwnd: HWND) -> BOOL;
    fn ShowWindow(hwnd: HWND, cmd: i32) -> BOOL;
    fn UpdateWindow(hwnd: HWND) -> BOOL;
    fn GetMessageW(msg: *mut Msg, hwnd: HWND, filter_min: u32, filter_max: u32) -> BOOL;
    fn TranslateMessage(msg: *const Msg) -> BOOL;
    fn DispatchMessageW(msg: *const Msg) -> LRESULT;
    fn PostQuitMessage(code: i32);
    fn DefWindowProcW(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT;
    fn BeginPaint(hwnd: HWND, ps: *mut PaintStruct) -> HDC;
    fn EndPaint(hwnd: HWND, ps: *const PaintStruct) -> BOOL;
    fn InvalidateRect(hwnd: HWND, rect: *const Rect, erase: BOOL) -> BOOL;
    fn SetTimer(hwnd: HWND, id: usize, ms: u32, cb: Handle) -> usize;
    fn GetClientRect(hwnd: HWND, rect: *mut Rect) -> BOOL;
    fn LoadCursorW(inst: HINST, name: *const u16) -> Handle;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateSolidBrush(color: u32) -> HBRUSH;
    fn SelectObject(dc: HDC, obj: HGDIOBJ) -> HGDIOBJ;
    fn DeleteObject(obj: HGDIOBJ) -> BOOL;
    fn CreateFontW(
        h: i32,
        w: i32,
        esc: i32,
        orient: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        charset: u32,
        out_prec: u32,
        clip_prec: u32,
        quality: u32,
        pitch: u32,
        face: *const u16,
    ) -> HFONT;
    fn SetBkMode(dc: HDC, mode: i32) -> i32;
    fn SetTextColor(dc: HDC, color: u32) -> u32;
    fn FillRect(dc: HDC, rect: *const Rect, brush: HBRUSH) -> BOOL;
    fn DrawTextW(dc: HDC, text: *const u16, len: i32, rect: *mut Rect, fmt: u32) -> i32;
    fn CreateCompatibleDC(dc: HDC) -> HDC;
    fn CreateCompatibleBitmap(dc: HDC, w: i32, h: i32) -> Handle;
    fn BitBlt(
        dest: HDC,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        src: HDC,
        sx: i32,
        sy: i32,
        raster: u32,
    ) -> BOOL;
    fn DeleteDC(dc: HDC) -> BOOL;
}

// --- constants (winuser.h / wingdi.h) ---
const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
const CW_USEDEFAULT: i32 = i32::MIN; // 0x8000_0000 as int
const CS_HREDRAW: u32 = 0x0002;
const CS_VREDRAW: u32 = 0x0001;
const IDC_ARROW: *const u16 = 32512 as *const u16;
const SW_SHOWNORMAL: i32 = 1;
const WM_CREATE: u32 = 0x0001;
const WM_CLOSE: u32 = 0x0010;
const WM_DESTROY: u32 = 0x0002;
const WM_PAINT: u32 = 0x000F;
const WM_TIMER: u32 = 0x0113;
const DT_SINGLELINE: u32 = 0x0020;
const DT_VCENTER: u32 = 0x000C;
const DT_NOPREFIX: u32 = 0x0400;
const DT_END_ELLIPSIS: u32 = 0x8000;
const DT_RIGHT: u32 = 0x0002;
const TRANSPARENT: i32 = 1;
const SRCCOPY: u32 = 0x00CC_0020;
const TIMER_ID: usize = 1;

/// COLORREF is 0x00BBGGRR.
const fn rgb(r: u32, g: u32, b: u32) -> u32 {
    r | (g << 8) | (b << 16)
}

const C_BG: u32 = rgb(250, 250, 250);
const C_FG: u32 = rgb(32, 32, 32);
const C_GRAY: u32 = rgb(110, 110, 110);
const C_LINE: u32 = rgb(225, 225, 225);
const C_ONLINE: u32 = rgb(28, 140, 28);
const C_OFFLINE: u32 = rgb(190, 30, 30);
const C_LINKERR: u32 = rgb(210, 120, 0);

// --- app state (single window, single UI thread) ---

/// Everything the window needs, owned by the UI thread.
struct App {
    hwnd: HWND,
    rx: Receiver<Sweep>,
    cfg: Arc<Mutex<DeviceConfig>>,
    cfg_path: PathBuf,
    device_name: String,
    notice: Option<String>,
    latest: Option<Sweep>,
    tick: u32,
    last_mtime: Option<SystemTime>,
    stop: Arc<AtomicBool>,
    dirty: bool,
}

/// SAFETY: written once before `CreateWindowExW`, read by the wndproc on the
/// same thread; freed in `run` after the message loop ends. Single window.
static mut APP: *mut App = ptr::null_mut();

extern "system" fn wnd_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            // SAFETY: paint only touches GDI + APP, valid for the loop.
            unsafe { paint(hwnd) };
            0
        }
        WM_TIMER => {
            on_timer();
            0
        }
        WM_CLOSE => {
            crate::log("WM_CLOSE");
            unsafe { DestroyWindow(hwnd) };
            0
        }
        WM_DESTROY => {
            crate::log("WM_DESTROY");
            // SAFETY: APP is set for the whole message loop.
            unsafe { (*APP).stop.store(true, Ordering::SeqCst) };
            unsafe { PostQuitMessage(0) };
            0
        }
        WM_CREATE => 0,
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

/// Timer tick: drain sweep results, hot-reload the config every ~2 s,
/// repaint when something changed.
fn on_timer() {
    // SAFETY: message loop invariant.
    unsafe {
        let app = &mut *APP;
        while let Ok(s) = app.rx.try_recv() {
            app.latest = Some(s);
            app.dirty = true;
        }
        app.tick = app.tick.wrapping_add(1);
        if app.tick % 8 == 0 {
            check_config_reload(app);
        }
        if app.dirty {
            app.dirty = false;
            InvalidateRect(app.hwnd, ptr::null(), 0);
        }
    }
}

/// Reload `mcu_devices.toml` when its mtime changed (the poller picks the
/// new list up on its next sweep through the shared `Arc<Mutex<..>>`).
fn check_config_reload(app: &mut App) {
    let mtime = fs::metadata(&app.cfg_path)
        .ok()
        .and_then(|m| m.modified().ok());
    if mtime == app.last_mtime {
        return;
    }
    app.last_mtime = mtime;
    match config::load(&app.cfg_path) {
        Ok(cfg) => {
            app.device_name = cfg.device.name.clone();
            *app.cfg.lock().unwrap_or_else(|e| e.into_inner()) = cfg;
            app.notice = None;
            app.dirty = true;
        }
        Err(e) => {
            app.notice = Some(e);
            app.dirty = true;
        }
    }
}

// --- painting (GDI, double-buffered against flicker) ---

use bpic_gui::poll::McuSnapshot;

const ROW_H: i32 = 30;
const HEADER_H: i32 = 100;
const FOOTER_H: i32 = 44;

unsafe fn text(dc: HDC, x: i32, y: i32, w: i32, h: i32, s: &str, fmt: u32, color: u32) {
    let t: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
    SetTextColor(dc, color);
    let mut r = Rect {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    };
    DrawTextW(
        dc,
        t.as_ptr(),
        -1,
        &mut r,
        fmt | DT_SINGLELINE | DT_NOPREFIX,
    );
}

unsafe fn fill(dc: HDC, x: i32, y: i32, w: i32, h: i32, color: u32) {
    let b = CreateSolidBrush(color);
    let r = Rect {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    };
    FillRect(dc, &r, b);
    DeleteObject(b as HGDIOBJ);
}

fn state_color(state: State) -> u32 {
    match state {
        State::Online => C_ONLINE,
        State::Offline => C_OFFLINE,
        State::LinkError => C_LINKERR,
    }
}

fn format_age(ms: u128) -> String {
    if ms < 1_500 {
        "just now".to_string()
    } else if ms < 60_000 {
        format!("{}s ago", ms / 1_000)
    } else {
        format!("{}m {:02}s ago", ms / 60_000, (ms / 1_000) % 60)
    }
}

unsafe fn draw_ui(dc: HDC, w: i32, h: i32) {
    fill(dc, 0, 0, w, h, C_BG);
    SetBkMode(dc, TRANSPARENT);

    let face: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
    let f_title = CreateFontW(-22, 0, 0, 0, 600, 0, 0, 1, 0, 0, 0, 0, face.as_ptr());
    let f_body = CreateFontW(-15, 0, 0, 0, 400, 0, 0, 1, 0, 0, 0, 0, face.as_ptr());

    // SAFETY: APP is set for the message loop's lifetime.
    let app = &*APP;

    let old_t = SelectObject(dc, f_title as HGDIOBJ);
    text(dc, 18, 12, w - 36, 34, &app.device_name, 0, C_FG);
    SelectObject(dc, f_body as HGDIOBJ);
    let _ = old_t;
    text(
        dc,
        18,
        50,
        w - 36,
        22,
        "WIB/TIB MCU monitor — ONLINE = the port answers '_done'",
        DT_END_ELLIPSIS,
        C_GRAY,
    );

    let rows: &[McuSnapshot] = match &app.latest {
        Some(s) => &s.rows,
        None => &[],
    };
    let online = rows.iter().filter(|r| r.state == State::Online).count();
    let counts = if rows.is_empty() {
        let n = app.cfg.lock().unwrap_or_else(|e| e.into_inner()).count();
        if n == 0 {
            "waiting for first sweep…".to_string()
        } else {
            format!("waiting for first sweep… ({n} MCU configured)")
        }
    } else {
        format!("{online} of {} online", rows.len())
    };
    let counts_color = if !rows.is_empty() && online == rows.len() {
        C_ONLINE
    } else {
        C_FG
    };
    text(dc, 18, 74, 300, 22, &counts, DT_END_ELLIPSIS, counts_color);
    text(
        dc,
        330,
        74,
        (w - 348).max(60),
        22,
        &format!("config: {}", app.cfg_path.display()),
        DT_END_ELLIPSIS,
        C_GRAY,
    );

    let visible = ((h - HEADER_H - FOOTER_H) / ROW_H).max(0) as usize;
    for (i, row) in rows.iter().enumerate().take(visible) {
        let y = HEADER_H + i as i32 * ROW_H;
        fill(dc, 12, y + ROW_H - 1, w - 24, 1, C_LINE);
        fill(dc, 18, y + 8, 14, 14, state_color(row.state));
        text(
            dc,
            44,
            y,
            160,
            ROW_H,
            &row.label,
            DT_VCENTER | DT_END_ELLIPSIS,
            C_FG,
        );
        text(dc, 210, y, 90, ROW_H, &row.port, DT_VCENTER, C_GRAY);
        text(
            dc,
            310,
            y,
            110,
            ROW_H,
            row.state.label(),
            DT_VCENTER,
            state_color(row.state),
        );
        text(
            dc,
            430,
            y,
            (w - 430 - 150).max(60),
            ROW_H,
            &row.detail,
            DT_VCENTER | DT_END_ELLIPSIS,
            C_GRAY,
        );
        let age = row
            .age_ms
            .map(format_age)
            .unwrap_or_else(|| "never".to_string());
        text(
            dc,
            w - 145,
            y,
            130,
            ROW_H,
            &age,
            DT_VCENTER | DT_RIGHT,
            C_GRAY,
        );
    }
    if app.latest.is_none() {
        text(
            dc,
            18,
            HEADER_H + 8,
            w - 36,
            24,
            "waiting for first sweep…",
            0,
            C_GRAY,
        );
    }

    let fy = h - FOOTER_H + 8;
    if let Some(n) = &app.notice {
        text(dc, 18, fy, w - 36, 26, n, DT_END_ELLIPSIS, C_LINKERR);
    } else if rows.len() > visible {
        text(
            dc,
            18,
            fy,
            w - 36,
            26,
            &format!("+{} more — enlarge the window", rows.len() - visible),
            DT_END_ELLIPSIS,
            C_GRAY,
        );
    } else {
        text(
            dc, 18, fy, w - 36, 26,
            "edit mcu_devices.toml to change the MCU list — changes reload automatically • close to exit",
            DT_END_ELLIPSIS, C_GRAY,
        );
    }

    DeleteObject(f_title as HGDIOBJ);
    DeleteObject(f_body as HGDIOBJ);
}

unsafe fn paint(hwnd: HWND) {
    let mut ps: PaintStruct = zeroed();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rc: Rect = zeroed();
    GetClientRect(hwnd, &mut rc);
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    let mem = CreateCompatibleDC(hdc);
    let bmp = CreateCompatibleBitmap(hdc, w.max(1), h.max(1));
    let old = SelectObject(mem, bmp as HGDIOBJ);
    draw_ui(mem, w, h);
    BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
    SelectObject(mem, old);
    DeleteObject(bmp);
    DeleteDC(mem);
    EndPaint(hwnd, &ps);
}

/// Everything `run` needs from the caller (config shared with the poller,
/// channel fed by it, stop flag both sides honour).
pub struct Launch {
    pub cfg: Arc<Mutex<DeviceConfig>>,
    pub cfg_path: PathBuf,
    pub notice: Option<String>,
    pub rx: Receiver<Sweep>,
    pub stop: Arc<AtomicBool>,
}

/// Register the window class, create the window, run the message loop until
/// the user closes it. Returns the exit code (WM_QUIT wParam).
pub fn run(launch: Launch) -> i32 {
    // SAFETY: single-window program. APP is set before any window message can
    // arrive, lives for the whole loop, and is freed after it.
    unsafe {
        let device_name = launch
            .cfg
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .device
            .name
            .clone();
        let app = Box::new(App {
            hwnd: ptr::null_mut(),
            rx: launch.rx,
            cfg: launch.cfg,
            cfg_path: launch.cfg_path.clone(),
            device_name,
            notice: launch.notice,
            latest: None,
            tick: 0,
            last_mtime: fs::metadata(&launch.cfg_path)
                .ok()
                .and_then(|m| m.modified().ok()),
            stop: launch.stop,
            dirty: true,
        });
        APP = Box::into_raw(app);

        let class_w: Vec<u16> = "bpic.mcu.monitor\0".encode_utf16().collect();
        let title_w: Vec<u16> = format!("{}\0", (*APP).device_name).encode_utf16().collect();
        let hinst = GetModuleHandleW(ptr::null());
        let cls = WndClassExW {
            cb_size: size_of::<WndClassExW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            wnd_proc: wnd_proc,
            cls_extra: 0,
            wnd_extra: 0,
            h_instance: hinst,
            h_icon: ptr::null_mut(),
            h_cursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
            h_br_background: ptr::null_mut(),
            l_menu_name: ptr::null(),
            l_class_name: class_w.as_ptr(),
            h_icon_sm: ptr::null_mut(),
        };
        if RegisterClassExW(&cls) == 0 {
            crate::log("RegisterClassExW failed");
            return 1;
        }
        crate::log("class registered");
        let hwnd = CreateWindowExW(
            0,
            class_w.as_ptr(),
            title_w.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            980,
            640,
            ptr::null_mut(),
            ptr::null_mut(),
            hinst,
            ptr::null_mut(),
        );
        if hwnd == ptr::null_mut() {
            crate::log("CreateWindowExW failed");
            return 1;
        }
        crate::log(&format!("window created hwnd={hwnd:p}"));
        (*APP).hwnd = hwnd;
        ShowWindow(hwnd, SW_SHOWNORMAL);
        UpdateWindow(hwnd);
        SetTimer(hwnd, TIMER_ID, 250, ptr::null_mut());

        let mut msg: Msg = zeroed();
        let code = loop {
            let ret = GetMessageW(&mut msg, ptr::null_mut(), 0, 0);
            if ret <= 0 {
                crate::log(&format!("GetMessageW ret={ret} msg={:#x}", msg.msg));
                break msg.wparam as i32;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        };
        crate::log(&format!("loop ended code={code}"));

        let _ = Box::from_raw(APP);
        APP = ptr::null_mut();
        code
    }
}
