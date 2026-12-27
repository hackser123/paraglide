//! Seeing the screen, and moving the mouse and keyboard.

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use crate::react::Picture;
use crate::risk::{Control, Kind};
use anyhow::{Context, Result, bail, ensure};
use std::ffi::c_void;
use std::mem::size_of;
use std::thread::sleep;
use std::time::Duration;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PWSTR};

const MAX_WIDTH: i32 = 1280;

/// The part of the desktop in the last screenshot, and the size Claude saw it at.
#[derive(Clone, Copy, Debug)]
pub struct View {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub shown_w: i32,
    pub shown_h: i32,
}

impl View {
    pub fn new(r: RECT) -> Self {
        let (width, height) = (r.right - r.left, r.bottom - r.top);
        let shown_w = width.min(MAX_WIDTH);
        View { left: r.left, top: r.top, width, height, shown_w, shown_h: (height * shown_w / width.max(1)).max(1) }
    }
    pub fn to_screen(self, x: f64, y: f64) -> Result<POINT> {
        ensure!(
            x >= 0.0 && y >= 0.0 && x < self.shown_w as f64 && y < self.shown_h as f64,
            "({x}, {y}) is outside the {}x{} screenshot",
            self.shown_w,
            self.shown_h
        );
        Ok(POINT {
            x: self.left + ((x + 0.5) * self.width as f64 / self.shown_w as f64) as i32,
            y: self.top + ((y + 0.5) * self.height as f64 / self.shown_h as f64) as i32,
        })
    }
}

pub fn monitors() -> Vec<RECT> {
    unsafe extern "system" fn add(_: HMONITOR, _: HDC, r: *mut RECT, out: LPARAM) -> BOOL {
        unsafe { (*(out.0 as *mut Vec<RECT>)).push(*r) };
        true.into()
    }
    let mut v: Vec<RECT> = vec![];
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(add), LPARAM(&mut v as *mut _ as isize));
    }
    // The main monitor starts at 0,0.
    v.sort_by_key(|r| ((r.left, r.top) != (0, 0), r.left, r.top));
    v
}

/// Copies a rectangle of the desktop, as blue, green, red and an unused byte per pixel.
pub fn grab(r: RECT) -> Result<Vec<u8>> {
    let _hidden = crate::shot::hide();
    as_shared(r)
}

/// The same, as a screen share shows it: with our windows, if the user wants that.
pub fn as_shared(r: RECT) -> Result<Vec<u8>> {
    grab_as(r, r.right - r.left, r.bottom - r.top, true)
}

/// The same, scaled to `to_w` by `to_h`. Windows does the scaling, which is much faster than doing it here.
fn grab_as(r: RECT, to_w: i32, to_h: i32, smooth: bool) -> Result<Vec<u8>> {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    ensure!(w > 0 && h > 0 && to_w > 0 && to_h > 0, "empty area");
    let mut px = vec![0u8; (to_w * to_h * 4) as usize];
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, to_w, to_h);
        let old = SelectObject(mem, bmp.into());
        let copied = if (to_w, to_h) == (w, h) {
            BitBlt(mem, 0, 0, w, h, Some(screen), r.left, r.top, SRCCOPY)
        } else {
            SetStretchBltMode(mem, if smooth { HALFTONE } else { COLORONCOLOR });
            let _ = SetBrushOrgEx(mem, 0, 0, None);
            StretchBlt(mem, 0, 0, to_w, to_h, Some(screen), r.left, r.top, w, h, SRCCOPY).ok()
        };
        SelectObject(mem, old);
        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = to_w;
        info.bmiHeader.biHeight = -to_h; // top row first
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        let rows = GetDIBits(mem, bmp, 0, to_h as u32, Some(px.as_mut_ptr() as *mut c_void), &mut info, DIB_RGB_COLORS);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        copied.context("could not copy the screen")?;
        ensure!(rows == to_h, "could not read the screen");
    }
    Ok(px)
}

/// A quick copy at the size Claude sees, for finding things in it.
pub fn snap(r: RECT, w: i32, h: i32) -> Result<Picture> {
    let _hidden = crate::shot::hide();
    Ok(Picture { px: grab_as(r, w, h, false)?, width: w as usize })
}

/// A tiny copy of the screen, only for noticing changes.
pub fn glance(r: RECT) -> Result<Vec<u8>> {
    let mut px = grab_as(r, 160, 90, false)?;
    // Hiding our windows for this would make them blink in a screen share, so leave their places empty.
    if crate::shot::visible() {
        for o in our_places() {
            let x = |v: i32| ((v - r.left) * 160 / (r.right - r.left).max(1)).clamp(0, 160);
            let y = |v: i32| ((v - r.top) * 90 / (r.bottom - r.top).max(1)).clamp(0, 90);
            for row in y(o.top)..(y(o.bottom) + 1).min(90) {
                let (a, b) = (row * 160 + x(o.left), row * 160 + (x(o.right) + 1).min(160));
                px[a as usize * 4..b as usize * 4].fill(0);
            }
        }
    }
    Ok(px)
}

/// True if two glances show the same screen, ignoring small things such as a clock or a blinking cursor.
pub fn alike(a: &[u8], b: &[u8]) -> bool {
    let differ = a.chunks_exact(4).zip(b.chunks_exact(4)).filter(|(p, q)| (0..3).any(|i| p[i].abs_diff(q[i]) > 24)).count();
    a.len() == b.len() && differ * 4 * 200 <= a.len()
}

/// Copies a rectangle of the desktop as a JPEG. Our own panel is excluded by Windows.
pub fn capture(r: RECT) -> Result<Vec<u8>> {
    Ok(photo(r)?.0)
}

/// The same, together with the pixels it was made from.
pub fn photo(r: RECT) -> Result<(Vec<u8>, Picture)> {
    let v = View::new(r);
    let px = {
        let _hidden = crate::shot::hide();
        grab_as(r, v.shown_w, v.shown_h, true)?
    };
    jpeg(px, v)
}

/// For pixels that are there already, at full size.
pub fn encode(px: Vec<u8>, w: i32, h: i32, v: View) -> Result<(Vec<u8>, Picture)> {
    if (w, h) == (v.shown_w, v.shown_h) {
        return jpeg(px, v);
    }
    let full = image::RgbaImage::from_raw(w as u32, h as u32, px).context("wrong size")?;
    jpeg(image::imageops::thumbnail(&full, v.shown_w as u32, v.shown_h as u32).into_raw(), v)
}

fn jpeg(px: Vec<u8>, v: View) -> Result<(Vec<u8>, Picture)> {
    let rgb: Vec<u8> = px.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
    let mut out = vec![];
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80).encode(&rgb, v.shown_w as u32, v.shown_h as u32, image::ExtendedColorType::Rgb8)?;
    Ok((out, Picture { px, width: v.shown_w as usize }))
}

fn pid_of(w: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(w, Some(&mut pid)) };
    pid
}
pub fn is_ours(w: HWND) -> bool {
    pid_of(w) == std::process::id()
}
pub fn window_at(p: POINT) -> HWND {
    unsafe { GetAncestor(WindowFromPoint(p), GA_ROOT) }
}
pub fn window_rect(w: HWND) -> RECT {
    let mut r = RECT::default();
    let _ = unsafe { GetWindowRect(w, &mut r) };
    r
}
pub fn foreground() -> HWND {
    unsafe { GetForegroundWindow() }
}
pub fn activate(w: HWND) {
    unsafe {
        let _ = SetForegroundWindow(w);
    }
}
/// Windows only lets a program that just sent input bring a window to the front. This key does nothing.
pub fn may_activate() {
    const UNUSED: u16 = 0xE8;
    let _ = send(&[keyboard(UNUSED, 0, KEYBD_EVENT_FLAGS(0)), keyboard(UNUSED, 0, KEYEVENTF_KEYUP)]);
    #[cfg(test)]
    TIMES.fetch_sub(1, Relaxed);
}
pub fn class(w: HWND) -> String {
    let mut buf = [0u16; 200];
    let n = unsafe { GetClassNameW(w, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}
pub fn title(w: HWND) -> String {
    let mut buf = [0u16; 300];
    let n = unsafe { GetWindowTextW(w, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub fn process_name(w: HWND) -> String {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid_of(w)) else { return String::new() };
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buf[..n as usize]).to_lowercase();
        let file = path.rsplit('\\').next().unwrap_or("");
        file.strip_suffix(".exe").unwrap_or(file).to_string()
    }
}

pub fn dpi_aware() {
    use windows::Win32::UI::HiDpi::*;
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// Removes the border and rounded frame Windows 11 draws around every window.
pub fn no_frame() {
    use windows::Win32::Graphics::Dwm::*;
    unsafe extern "system" fn each(w: HWND, _: LPARAM) -> BOOL {
        unsafe {
            if is_ours(w) {
                // The outline comes with the caption style, which the window has even without a title bar.
                let style = GetWindowLongPtrW(w, GWL_STYLE);
                let edges = (WS_CAPTION | WS_THICKFRAME).0 as isize;
                if style & edges != 0 {
                    SetWindowLongPtrW(w, GWL_STYLE, style & !edges | WS_POPUP.0 as isize);
                    let same = SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_ASYNCWINDOWPOS;
                    let _ = SetWindowPos(w, None, 0, 0, 0, 0, same);
                    // The window library keeps one row at the top that nothing draws on, so cut it off.
                    // Windows owns the region afterwards. It is larger than any screen, so resizing is fine.
                    let below = windows::Win32::Graphics::Gdi::CreateRectRgn(0, 1, 20000, 20000);
                    windows::Win32::Graphics::Gdi::SetWindowRgn(w, Some(below), true);
                }
                let (square, none) = (DWMWCP_DONOTROUND, DWMWA_COLOR_NONE);
                let _ = DwmSetWindowAttribute(w, DWMWA_WINDOW_CORNER_PREFERENCE, &square as *const _ as _, 4);
                let _ = DwmSetWindowAttribute(w, DWMWA_BORDER_COLOR, &none as *const _ as _, 4);
            }
        }
        true.into()
    }
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(0));
    }
}

/// Lets a developer photograph the panel with PARAGLIDE_SHOW. It is hidden at first, for a clean background.
pub fn photo_time() -> bool {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let start = *START.get_or_init(std::time::Instant::now);
    cfg!(debug_assertions) && std::env::var_os("PARAGLIDE_SHOW").is_some() && start.elapsed().as_millis() > 1600
}

fn our_places() -> Vec<RECT> {
    unsafe extern "system" fn each(w: HWND, out: LPARAM) -> BOOL {
        unsafe {
            let mut r = RECT::default();
            if is_ours(w) && IsWindowVisible(w).as_bool() && GetWindowRect(w, &mut r).is_ok() && r.right > r.left {
                (*(out.0 as *mut Vec<RECT>)).push(r);
            }
        }
        true.into()
    }
    let mut all = vec![];
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&mut all as *mut _ as isize)) };
    all
}

/// Hides our windows from screenshots, so Claude never sees or reads its own controls. If the user wants
/// them in screen shares, they are only hidden while a screenshot is taken.
pub fn hide_from_capture() {
    // Whoever comes last decides by how things are now, not by how they were.
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    unsafe extern "system" fn each(w: HWND, _: LPARAM) -> BOOL {
        unsafe {
            if is_ours(w) && IsWindowVisible(w).as_bool() {
                let _ = SetWindowDisplayAffinity(w, if photo_time() || crate::shot::visible() { WDA_NONE } else { WDA_EXCLUDEFROMCAPTURE });
            }
        }
        true.into()
    }
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(0));
    }
}

pub fn com() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

fn kind_of(e: &IUIAutomationElement) -> Kind {
    #[allow(non_upper_case_globals)]
    match unsafe { e.CurrentControlType() }.unwrap_or_default() {
        UIA_ButtonControlTypeId | UIA_SplitButtonControlTypeId => Kind::Button,
        UIA_HyperlinkControlTypeId => Kind::Link,
        UIA_MenuItemControlTypeId => Kind::MenuItem,
        UIA_CheckBoxControlTypeId | UIA_RadioButtonControlTypeId => Kind::CheckBox,
        UIA_EditControlTypeId => Kind::Edit,
        UIA_ComboBoxControlTypeId => Kind::ComboBox,
        UIA_DocumentControlTypeId => Kind::Document,
        UIA_ListItemControlTypeId | UIA_TreeItemControlTypeId | UIA_DataItemControlTypeId => Kind::ListItem,
        UIA_TabItemControlTypeId => Kind::Tab,
        UIA_TextControlTypeId => Kind::Text,
        _ => Kind::Other,
    }
}

fn describe(e: IUIAutomationElement, uia: &IUIAutomation, w: HWND) -> Control {
    describe_with(e, uia, w).1
}

/// The same, with the control that it describes.
pub fn describe_with(e: IUIAutomationElement, uia: &IUIAutomation, w: HWND) -> (IUIAutomationElement, Control) {
    unsafe {
        let mut best = e.clone();
        // A click on a button's text or icon is a click on the button.
        if matches!(kind_of(&e), Kind::Text | Kind::Other)
            && let Ok(walk) = uia.ControlViewWalker()
        {
            let mut cur = e;
            for _ in 0..4 {
                let Ok(up) = walk.GetParentElement(&cur) else { break };
                match kind_of(&up) {
                    Kind::Text | Kind::Other => cur = up,
                    Kind::Document => break,
                    _ => {
                        best = up;
                        break;
                    }
                }
            }
        }
        let mut name = best.CurrentName().map(|s| String::from_utf16_lossy(&s)).unwrap_or_default();
        if name.trim().is_empty() {
            name = best.CurrentHelpText().map(|s| String::from_utf16_lossy(&s)).unwrap_or_default();
        }
        let c = Control {
            name,
            kind: kind_of(&best),
            window: title(w),
            process: process_name(w),
            password: best.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(false),
        };
        (best, c)
    }
}

pub fn automation() -> windows::core::Result<IUIAutomation> {
    unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
}
fn unknown(w: HWND) -> Control {
    Control { window: title(w), process: process_name(w), ..Default::default() }
}
pub fn control_at(p: POINT) -> Control {
    let w = window_at(p);
    let found = automation().and_then(|u| unsafe { u.ElementFromPoint(p) }.map(|e| describe(e, &u, w)));
    found.unwrap_or_else(|_| unknown(w))
}
/// The focused control as it is, with no climbing, so a text box stays a text box.
pub fn focused() -> Control {
    let w = foreground();
    let found = automation().and_then(|u| unsafe { u.GetFocusedElement() }.map(|e| describe(e, &u, w)));
    found.unwrap_or_else(|_| unknown(w))
}

pub fn cursor() -> POINT {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    p
}

pub fn move_to(p: POINT) -> Result<()> {
    unsafe { SetCursorPos(p.x, p.y) }.context("could not move the mouse")?;
    // Games such as Roblox only notice a mouse that really moves, so nudge it there and back.
    let nudge = |dx: i32| {
        let mi = MOUSEINPUT { dx, dwFlags: MOUSEEVENTF_MOVE, ..Default::default() };
        send(&[INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi } }])
    };
    nudge(1)?;
    sleep(Duration::from_millis(12));
    nudge(-1)?;
    sleep(Duration::from_millis(12));
    // Mouse acceleration can round the nudge differently.
    unsafe { SetCursorPos(p.x, p.y) }.context("could not move the mouse")
}

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn GetTickCount() -> u32;
}
/// When the real mouse or keyboard was used last, by us and by the user.
static SENT: AtomicU32 = AtomicU32::new(0);
static TOUCHED: AtomicU32 = AtomicU32::new(0);
/// How often we used them, and a user that is always busy.
#[cfg(test)]
pub static TIMES: AtomicU32 = AtomicU32::new(0);
#[cfg(test)]
pub static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Notes when the user last did something. Windows only knows the last input, whoever it was from.
fn touched() -> u32 {
    let mut i = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    let _ = unsafe { GetLastInputInfo(&mut i) };
    if i.dwTime.wrapping_sub(SENT.load(Relaxed)) as i32 > 40 {
        TOUCHED.store(i.dwTime, Relaxed);
    }
    TOUCHED.load(Relaxed)
}

/// How long the user has not touched the mouse or keyboard.
pub fn user_idle() -> Duration {
    #[cfg(test)]
    if BUSY.load(Relaxed) {
        return Duration::from_secs(1);
    }
    let last = touched();
    Duration::from_millis(unsafe { GetTickCount() }.wrapping_sub(last) as u64)
}

fn send(inputs: &[INPUT]) -> Result<()> {
    touched();
    let n = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
    SENT.store(unsafe { GetTickCount() }, Relaxed);
    #[cfg(test)]
    TIMES.fetch_add(1, Relaxed);
    ensure!(n as usize == inputs.len(), "Windows blocked the input. The window may be running as administrator.");
    Ok(())
}
fn mouse(flags: MOUSE_EVENT_FLAGS, data: i32) -> INPUT {
    let mi = MOUSEINPUT { dwFlags: flags, mouseData: data as u32 as _, ..Default::default() };
    INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi } }
}
fn keyboard(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    // Games read the physical key, so say which one it is.
    let scan = if vk != 0 && scan == 0 { unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) as u16 } } else { scan };
    let ki = KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, ..Default::default() };
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki } }
}

pub fn click(p: POINT, button: &str, count: u32) -> Result<()> {
    let (down, up) = match button {
        "left" => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        "right" => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        "middle" => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
        b => bail!("unknown mouse button {b}"),
    };
    move_to(p)?;
    for i in 0..count.clamp(1, 3) {
        if i > 0 {
            sleep(Duration::from_millis(40));
        }
        // Games check the button once per frame, so hold it for a few.
        send(&[mouse(down, 0)])?;
        sleep(Duration::from_millis(45));
        send(&[mouse(up, 0)])?;
    }
    Ok(())
}

pub fn drag(a: POINT, b: POINT) -> Result<()> {
    move_to(a)?;
    send(&[mouse(MOUSEEVENTF_LEFTDOWN, 0)])?;
    let mut moved = Ok(());
    for i in 1..=15 {
        moved = move_to(POINT { x: a.x + (b.x - a.x) * i / 15, y: a.y + (b.y - a.y) * i / 15 });
        if moved.is_err() {
            break;
        }
    }
    // Always let go of the button.
    send(&[mouse(MOUSEEVENTF_LEFTUP, 0)])?;
    moved
}

pub fn scroll(p: POINT, amount: i32) -> Result<()> {
    move_to(p)?;
    send(&[mouse(MOUSEEVENTF_WHEEL, -amount.clamp(-30, 30) * 120)])
}

/// Types text, giving up as soon as `stop` says so.
pub fn type_text(text: &str, stop: impl Fn() -> bool) -> Result<()> {
    for ch in text.replace("\r\n", "\n").chars() {
        ensure!(!stop(), "stopped by the user");
        match ch {
            '\n' | '\r' => press(&[VK_RETURN.0])?,
            '\t' => press(&[VK_TAB.0])?,
            _ => {
                let mut buf = [0u16; 2];
                for u in ch.encode_utf16(&mut buf) {
                    send(&[keyboard(0, *u, KEYEVENTF_UNICODE), keyboard(0, *u, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP)])?;
                }
            }
        }
        sleep(Duration::from_millis(4));
    }
    Ok(())
}

/// The keys that Paraglide pressed last.
static OURS: std::sync::Mutex<Vec<u16>> = std::sync::Mutex::new(vec![]);

/// True if one of these is a key that Paraglide pressed itself.
pub fn pressed_by_us(keys: &[u16]) -> bool {
    // Pressing Ctrl, Shift or Alt counts as the left one.
    let side = |k: u16| match k {
        0x10 => 0xA0,
        0x11 => 0xA2,
        0x12 => 0xA4,
        k => k,
    };
    OURS.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|k| keys.contains(&side(*k)))
}

fn downs_and_ups(vks: &[u16]) -> (Vec<INPUT>, Vec<INPUT>) {
    *OURS.lock().unwrap_or_else(|e| e.into_inner()) = vks.to_vec();
    let flags = |vk: u16| {
        // Arrows, Home/End, Page keys, Insert/Delete and the Windows key are "extended" keys.
        if matches!(vk, 0x21..=0x28 | 0x2D | 0x2E | 0x5B) { KEYEVENTF_EXTENDEDKEY } else { KEYBD_EVENT_FLAGS(0) }
    };
    let downs = vks.iter().map(|&v| keyboard(v, 0, flags(v))).collect();
    let ups = vks.iter().rev().map(|&v| keyboard(v, 0, flags(v) | KEYEVENTF_KEYUP)).collect();
    (downs, ups)
}

fn press(vks: &[u16]) -> Result<()> {
    let (mut seq, ups) = downs_and_ups(vks);
    seq.extend(ups);
    send(&seq)
}

/// Holds the keys down for `time`, or until `stop` says so. They are always let go again.
pub fn hold(combo: &str, time: Duration, stop: impl Fn() -> bool) -> Result<()> {
    let (downs, ups) = downs_and_ups(&parse_keys(combo)?);
    let end = std::time::Instant::now() + time;
    let pressed = send(&downs);
    while pressed.is_ok() && std::time::Instant::now() < end && !stop() {
        sleep(Duration::from_millis(10));
    }
    send(&ups).and(pressed)
}

#[cfg(test)]
pub fn hold_code(vk: u16, time: Duration) {
    let (downs, ups) = downs_and_ups(&[vk]);
    send(&downs).unwrap();
    sleep(time);
    send(&ups).unwrap();
}

pub fn parse_keys(combo: &str) -> Result<Vec<u16>> {
    combo
        .to_lowercase()
        .replace(' ', "")
        .split('+')
        .map(|k| {
            Ok(match k {
                "ctrl" => VK_CONTROL.0,
                "shift" => VK_SHIFT.0,
                "alt" => VK_MENU.0,
                "win" => VK_LWIN.0,
                "enter" => VK_RETURN.0,
                "tab" => VK_TAB.0,
                "esc" => VK_ESCAPE.0,
                "space" => VK_SPACE.0,
                "backspace" => VK_BACK.0,
                "delete" => VK_DELETE.0,
                "insert" => VK_INSERT.0,
                "home" => VK_HOME.0,
                "end" => VK_END.0,
                "pageup" => VK_PRIOR.0,
                "pagedown" => VK_NEXT.0,
                "up" => VK_UP.0,
                "down" => VK_DOWN.0,
                "left" => VK_LEFT.0,
                "right" => VK_RIGHT.0,
                _ if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() => k.as_bytes()[0].to_ascii_uppercase() as u16,
                _ => match k.strip_prefix('f').and_then(|n| n.parse::<u16>().ok()) {
                    Some(n @ 1..=12) => VK_F1.0 + n - 1,
                    _ => bail!("unknown key \"{k}\""),
                },
            })
        })
        .collect()
}

pub fn key(combo: &str) -> Result<()> {
    press(&parse_keys(combo)?)
}

/// Shortcuts that work in every app: Ctrl+Alt+Space shows or hides, Ctrl+Alt+D switches voice and typing.
pub fn hotkeys(pressed: impl Fn(bool) + Send + 'static) {
    std::thread::spawn(move || unsafe {
        let mods = MOD_CONTROL | MOD_ALT | MOD_NOREPEAT;
        let _ = RegisterHotKey(None, 1, mods, VK_SPACE.0 as u32);
        let _ = RegisterHotKey(None, 2, mods, b'D' as u32);
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            if m.message == WM_HOTKEY {
                pressed(m.wParam.0 == 1);
            }
        }
    });
}

/// True once per click by the user.
pub fn mouse_clicked() -> bool {
    [VK_LBUTTON, VK_RBUTTON].iter().fold(false, |any, k| unsafe { GetAsyncKeyState(k.0 as i32) } & 1 != 0 || any)
}

/// True once per press of Escape by the user.
pub fn escape_pressed() -> bool {
    unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) & 1 != 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_points_on_a_scaled_second_monitor() {
        let v = View::new(RECT { left: -1920, top: 0, right: 0, bottom: 1080 });
        assert_eq!((v.shown_w, v.shown_h), (1280, 720));
        let p = v.to_screen(640.0, 360.0).unwrap();
        assert!((p.x + 960).abs() <= 1 && (p.y - 540).abs() <= 1);
        assert!(v.to_screen(1280.0, 10.0).is_err());
        assert!(v.to_screen(-1.0, 10.0).is_err());
    }

    #[test]
    fn keys() {
        assert_eq!(parse_keys("Ctrl+Shift+T").unwrap(), vec![0x11, 0x10, 0x54]);
        assert_eq!(parse_keys("f12").unwrap(), vec![0x7B]);
        assert!(parse_keys("ctrl+banana").is_err());
        assert!(parse_keys("f13").is_err());
    }

    #[test]
    fn notices_changes_but_not_a_clock() {
        let a = vec![40u8; 160 * 90 * 4];
        let mut clock = a.clone();
        clock[..60 * 4].fill(200);
        assert!(alike(&a, &a) && alike(&a, &clock));
        let mut window = a.clone();
        window[..2000 * 4].fill(200);
        assert!(!alike(&a, &window) && !alike(&a, &a[4..]));
    }

    #[test]
    #[ignore = "reads the real screen"]
    fn screenshot_speed() {
        dpi_aware();
        let r = monitors()[0];
        let v = View::new(r);
        let time = |name: &str, f: &dyn Fn()| {
            let mut all: Vec<_> = (0..15).map(|_| { let s = std::time::Instant::now(); f(); s.elapsed() }).collect();
            all.sort();
            println!("{name}: middle {:?}, slowest {:?}", all[7], all[14]);
        };
        println!("{r:?} shown {}x{}", v.shown_w, v.shown_h);
        time("old way", &|| {
            let px = grab(r).unwrap();
            let rgb: Vec<u8> = px.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
            let img = image::RgbImage::from_raw((r.right - r.left) as u32, (r.bottom - r.top) as u32, rgb).unwrap();
            let img = image::imageops::resize(&img, v.shown_w as u32, v.shown_h as u32, image::imageops::FilterType::Triangle);
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut vec![], 80).encode_image(&img).unwrap();
        });
        time("new way", &|| { capture(r).unwrap(); });
        time("copy only, full size", &|| { grab(r).unwrap(); });
        time("copy only, shrunk", &|| { grab_as(r, v.shown_w, v.shown_h, true).unwrap(); });
        time("glance", &|| { glance(r).unwrap(); });
        std::fs::write(std::env::temp_dir().join("paraglide-shot.jpg"), capture(r).unwrap()).unwrap();
    }
}
