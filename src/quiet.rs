//! Working while the user uses the computer themselves: on the screen they see, or in a window behind theirs.
//!
//! Nothing here moves the mouse, presses real keys or keeps a window in front. Buttons are pressed
//! and text is entered through what Windows offers to screen readers, or with messages to the window.

use crate::react::Picture;
use crate::risk::{self, Control, Kind, Verdict, clip};
use crate::screen::{self, View};
use crate::shared::App;
use crate::tools::{permit, place, same};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::System::Com::*;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, BSTR, Interface};

/// The window that is worked in.
#[derive(Clone, Copy)]
pub struct Work {
    window: isize,
    /// Where it was in the last screenshot.
    at: RECT,
    /// The text box that was clicked last.
    spot: Option<POINT>,
    /// Enter or Tab may have moved on to another box, so typing needs a click first.
    lost: bool,
    /// The click on that text box was not sent yet. It would take the front from the user.
    owed: bool,
}

/// Shared with what runs in the background.
pub type Desk = Arc<Mutex<Option<Work>>>;

pub const SHARED: &str = "The user is using the computer too, and what they do does not stop you. Clicks, scrolling and typing go straight to the window you saw, without their mouse and keyboard, also if they cover it meanwhile. \
Some apps, above all games, ignore that. If nothing changed, do the step again with real set to true: it borrows their mouse or keyboard for a moment, and that app then always gets the real ones. Dragging, hovering, shortcuts and holding keys do so anyway, so use them only if you must. \
If the window you need is covered, call look with window set to part of its title to work behind the user's windows. Look again before you decide that something failed, because the user may have changed the screen.";

pub const HOW: &str = "The user is using the computer themselves, so you work in a window behind theirs, without their mouse and keyboard. \
Pick it with look and window set to part of its title, or open one with the open_app step. After that, look and act are about that window only. \
You can click, type, scroll, press single keys, and use open_app and open_url. You can't drag, hover, hold keys, use shortcuts such as ctrl+s, or play games. If the task needs that, tell the user to switch off \"Work while I use the PC\".";

/// The windows in the last screenshot of the screen, the front one first, and where they were.
#[derive(Clone, Default)]
pub struct Shown {
    front: isize,
    all: Vec<(isize, RECT)>,
}

pub fn shown() -> Shown {
    listed(false)
}
fn listed(ours: bool) -> Shown {
    unsafe extern "system" fn add(w: HWND, out: LPARAM) -> BOOL {
        unsafe { (*(out.0 as *mut Vec<HWND>)).push(w) };
        true.into()
    }
    let mut all: Vec<HWND> = vec![];
    let _ = unsafe { EnumWindows(Some(add), LPARAM(&mut all as *mut _ as isize)) };
    all.retain(|w| unsafe {
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(*w, DWMWA_CLOAKED, &mut cloaked as *mut _ as _, 4);
        let through = GetWindowLongPtrW(*w, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT.0 != 0;
        IsWindowVisible(*w).as_bool() && !IsIconic(*w).as_bool() && cloaked == 0 && !through && (ours || !screen::is_ours(*w))
    });
    Shown { front: screen::foreground().0 as isize, all: all.into_iter().map(|w| (w.0 as isize, rect(w))).collect() }
}

impl Shown {
    /// The window that was in front, unless it was ours.
    pub fn front(&self) -> Option<HWND> {
        Some(hwnd(self.front)).filter(|w| !w.is_invalid() && !screen::is_ours(*w) && unsafe { IsWindow(Some(*w)) }.as_bool())
    }

    /// The window that was at this point in the screenshot, and where it was. The user may have put another one there since.
    pub fn at(&self, p: POINT) -> Option<(HWND, RECT)> {
        let now = screen::window_at(p);
        let mine = now.is_invalid() || screen::is_ours(now);
        let real = |w: HWND| !screen::title(w).is_empty() || screen::class(w).starts_with("Shell_") || screen::class(w) == "#32768";
        // Clicks go through what still lies over the one that gets them, such as an invisible overlay.
        let all = listed(true).all;
        let level = |w: HWND| all.iter().position(|(o, _)| *o == w.0 as isize);
        let through = |w: HWND| level(w).zip(level(now)).is_some_and(|(a, b)| a < b);
        let was = self.all.iter().map(|(w, r)| (hwnd(*w), *r)).find(|(w, r)| inside(*r, p) && real(*w) && !through(*w));
        match was {
            // A menu or a list that this window opened just now.
            Some((w, _)) if !mine && now != w && screen::process_name(now) == screen::process_name(w) => Some((now, rect(now))),
            None if !mine => Some((now, rect(now))),
            was => was,
        }
    }
}

/// Aims at a window for the next step.
pub fn aim(desk: &Desk, w: HWND, at: RECT) {
    *desk.lock().unwrap() = Some(Work { window: w.0 as isize, at, spot: None, lost: false, owed: false });
}
pub fn aimed(desk: &Desk) -> Option<HWND> {
    desk.lock().unwrap().map(|k| hwnd(k.window)).filter(|w| unsafe { IsWindow(Some(*w)) }.as_bool())
}
/// Whether typing can go straight to a text box that was clicked.
pub fn has_box(desk: &Desk) -> bool {
    desk.lock().unwrap().is_some_and(|k| k.spot.is_some() && !k.lost)
}
/// Whether a key can be sent without the keyboard.
pub fn takes_key(keys: &str) -> bool {
    plain_key(keys).is_some()
}

fn hwnd(w: isize) -> HWND {
    HWND(w as *mut _)
}
fn rect(w: HWND) -> RECT {
    let mut r = RECT::default();
    let _ = unsafe { GetWindowRect(w, &mut r) };
    r
}

/// The windows a user would say are open, the front one first.
pub fn windows() -> Vec<(HWND, String)> {
    unsafe extern "system" fn add(w: HWND, out: LPARAM) -> BOOL {
        unsafe { (*(out.0 as *mut Vec<HWND>)).push(w) };
        true.into()
    }
    let mut all: Vec<HWND> = vec![];
    let _ = unsafe { EnumWindows(Some(add), LPARAM(&mut all as *mut _ as isize)) };
    all.into_iter()
        .filter(|w| unsafe {
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(*w, DWMWA_CLOAKED, &mut cloaked as *mut _ as _, 4);
            let tool = GetWindowLongPtrW(*w, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0;
            IsWindowVisible(*w).as_bool() && cloaked == 0 && !tool && !screen::is_ours(*w)
        })
        .map(|w| (w, screen::title(w)))
        .filter(|(_, t)| !t.is_empty() && t != "Program Manager")
        .collect()
}
pub fn names() -> String {
    windows().iter().take(25).map(|(_, t)| format!("\"{}\"", clip(t, 70))).collect::<Vec<_>>().join(", ")
}

/// Starts working in the window with this in its title.
pub fn pick(desk: &Desk, title: &str) -> Result<()> {
    let wanted = title.trim().to_lowercase();
    if wanted.is_empty() {
        *desk.lock().unwrap() = None;
        return Ok(());
    }
    let all = windows();
    let found = all.iter().find(|w| w.1.to_lowercase() == wanted).or_else(|| all.iter().find(|w| w.1.to_lowercase().contains(&wanted)));
    let (w, _) = found.with_context(|| format!("no window has that in its title. Open are: {}", names()))?;
    take(desk, *w);
    Ok(())
}

fn take(desk: &Desk, w: HWND) {
    unsafe {
        if IsIconic(w).as_bool() {
            // A minimized window draws nothing. Show it below the others.
            let _ = ShowWindow(w, SW_SHOWNOACTIVATE);
            send_back(w);
            sleep(Duration::from_millis(300));
        }
    }
    let mut desk = desk.lock().unwrap();
    let old = desk.filter(|o| o.window == w.0 as isize && o.at == rect(w));
    *desk = Some(Work { window: w.0 as isize, at: rect(w), spot: old.and_then(|o| o.spot), lost: old.is_some_and(|o| o.lost), owed: old.is_some_and(|o| o.owed) });
}

fn send_back(w: HWND) {
    let _ = unsafe { SetWindowPos(w, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) };
}

/// A picture of the window, also when others cover it. None: no window was picked.
pub fn look(desk: &Desk) -> Result<Option<(View, Vec<u8>, Picture, String)>> {
    let Some(work) = *desk.lock().unwrap() else { return Ok(None) };
    let mut w = hwnd(work.window);
    if !unsafe { IsWindow(Some(w)) }.as_bool() {
        *desk.lock().unwrap() = None;
        bail!("that window was closed. Open are: {}", names());
    }
    // A dialog that belongs to it comes first, such as "Save as".
    let dialog = unsafe { GetWindow(w, GW_ENABLEDPOPUP) }.unwrap_or_default();
    if !dialog.is_invalid() && dialog != w && unsafe { IsWindowVisible(dialog) }.as_bool() && !screen::title(dialog).is_empty() {
        w = dialog;
    }
    take(desk, w);
    let r = rect(w);
    let v = View::new(r);
    let (jpeg, seen) = screen::encode(print(w, r)?, r.right - r.left, r.bottom - r.top, v)?;
    Ok(Some((v, jpeg, seen, screen::title(w))))
}

/// A part of the window at full size, for small text.
pub fn zoom(desk: &Desk, v: View, n: [f64; 4]) -> Result<Vec<u8>> {
    let work = desk.lock().unwrap().context("no window was picked")?;
    let r = rect(hwnd(work.window));
    ensure!(r == work.at, "the window was moved or resized. Look again");
    let a = v.to_screen(n[0].max(0.0), n[1].max(0.0))?;
    let b = v.to_screen(n[2].min(v.shown_w as f64 - 1.0), n[3].min(v.shown_h as f64 - 1.0))?;
    ensure!(b.x > a.x && b.y > a.y, "region is empty");
    let (wide, w, h) = ((r.right - r.left) as usize, b.x - a.x, b.y - a.y);
    let px = print(hwnd(work.window), r)?;
    let part = (a.y - r.top..b.y - r.top).flat_map(|y| {
        let from = (y as usize * wide + (a.x - r.left) as usize) * 4;
        px[from..from + w as usize * 4].iter().copied()
    });
    Ok(screen::encode(part.collect(), w, h, View::new(RECT { left: a.x, top: a.y, right: b.x, bottom: b.y }))?.0)
}

fn print(w: HWND, r: RECT) -> Result<Vec<u8>> {
    /// Also what is drawn by the graphics card, as in browsers.
    const FULL: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(2);
    let (width, height) = (r.right - r.left, r.bottom - r.top);
    ensure!(width > 0 && height > 0, "that window has no size");
    let mut px = vec![0u8; (width * height * 4) as usize];
    unsafe {
        let dc = GetDC(None);
        let mem = CreateCompatibleDC(Some(dc));
        let bmp = CreateCompatibleBitmap(dc, width, height);
        let old = SelectObject(mem, bmp.into());
        let done = PrintWindow(w, mem, FULL).as_bool();
        SelectObject(mem, old);
        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        (info.bmiHeader.biWidth, info.bmiHeader.biHeight) = (width, -height);
        (info.bmiHeader.biPlanes, info.bmiHeader.biBitCount) = (1, 32);
        let rows = GetDIBits(mem, bmp, 0, height as u32, Some(px.as_mut_ptr() as _), &mut info, DIB_RGB_COLORS);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, dc);
        ensure!(done && rows == height, "that window can't be seen while it is behind others");
    }
    Ok(px)
}

fn inside(r: RECT, p: POINT) -> bool {
    p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

fn automation() -> Result<IUIAutomation> {
    unsafe {
        let u: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        if let Ok(u) = u.cast::<IUIAutomation2>() {
            // Pressing a button can open a dialog, and then only returns when that closes.
            let _ = u.SetTransactionTimeout(2500);
            let _ = u.SetAutoSetFocus(false);
        }
        Ok(u)
    }
}

/// The smallest control at a point of the window, whether or not others cover it.
fn control(u: &IUIAutomation, w: HWND, p: POINT) -> Result<IUIAutomationElement> {
    fn down(e: &IUIAutomationElement, any: &IUIAutomationCondition, keep: &IUIAutomationCacheRequest, p: POINT, until: Instant, best: &mut (i64, Option<IUIAutomationElement>)) {
        let Ok(all) = (unsafe { e.FindAllBuildCache(TreeScope_Children, any, keep) }) else { return };
        for i in 0..unsafe { all.Length() }.unwrap_or(0) {
            if Instant::now() > until {
                return;
            }
            let Ok(c) = (unsafe { all.GetElement(i) }) else { continue };
            let r = unsafe { c.CachedBoundingRectangle() }.unwrap_or_default();
            // Something without a size can still hold things that have one.
            if inside(r, p) || (r.right <= r.left) {
                let area = (r.right - r.left) as i64 * (r.bottom - r.top) as i64;
                if area > 0 && area <= best.0 {
                    *best = (area, Some(c.clone()));
                }
                down(&c, any, keep, p, until, best);
            }
        }
    }
    unsafe {
        let root = u.ElementFromHandle(w)?;
        let keep = u.CreateCacheRequest()?;
        keep.AddProperty(UIA_BoundingRectanglePropertyId)?;
        let mut best = (i64::MAX, None);
        down(&root, &u.ControlViewCondition()?, &keep, p, Instant::now() + Duration::from_secs(3), &mut best);
        Ok(best.1.unwrap_or(root))
    }
}

/// The innermost window at a point, for messages. In its own coordinates too.
fn child(w: HWND, p: POINT) -> (HWND, POINT) {
    let mut w = w;
    loop {
        let mut at = p;
        unsafe {
            let _ = ScreenToClient(w, &mut at);
            let c = ChildWindowFromPointEx(w, at, CWP_SKIPINVISIBLE | CWP_SKIPTRANSPARENT);
            if c.is_invalid() || c == w {
                return (w, at);
            }
            w = c;
        }
    }
}
fn post(w: HWND, message: u32, a: usize, b: isize) -> Result<()> {
    unsafe { PostMessageW(Some(w), message, WPARAM(a), LPARAM(b)) }.context("that window takes no messages. It may be running as administrator")
}
fn pair(p: POINT) -> isize {
    ((p.y as u16 as u32) << 16 | p.x as u16 as u32) as isize
}

fn pattern<T: Interface>(e: &IUIAutomationElement, id: UIA_PATTERN_ID) -> Option<T> {
    unsafe { e.GetCurrentPatternAs::<T>(id) }.ok()
}

/// Presses it the way a screen reader does. False if it has no such way.
fn press(e: &IUIAutomationElement) -> bool {
    unsafe {
        if let Some(p) = pattern::<IUIAutomationInvokePattern>(e, UIA_InvokePatternId) {
            let _ = p.Invoke(); // an error can also mean that it opened a dialog
            return true;
        }
        if let Some(p) = pattern::<IUIAutomationTogglePattern>(e, UIA_TogglePatternId) {
            return p.Toggle().is_ok();
        }
        if let Some(p) = pattern::<IUIAutomationSelectionItemPattern>(e, UIA_SelectionItemPatternId) {
            return p.Select().is_ok();
        }
        if let Some(p) = pattern::<IUIAutomationExpandCollapsePattern>(e, UIA_ExpandCollapsePatternId) {
            let open = p.CurrentExpandCollapseState().is_ok_and(|s| s == ExpandCollapseState_Expanded);
            return if open { p.Collapse() } else { p.Expand() }.is_ok();
        }
    }
    false
}

/// Whether text can be put in without a click, which would take the keyboard from the user.
fn takes_text(e: &IUIAutomationElement) -> bool {
    let own = unsafe { e.CurrentNativeWindowHandle() }.unwrap_or_default();
    (!own.is_invalid() && screen::class(own).to_lowercase().contains("edit"))
        || pattern::<IUIAutomationValuePattern>(e, UIA_ValuePatternId).is_some_and(|v| unsafe { v.CurrentIsReadOnly() }.is_ok_and(|r| !r.as_bool()))
}

fn tap(w: HWND, p: POINT) -> Result<()> {
    let (inner, at) = child(w, p);
    post(inner, WM_MOUSEMOVE, 0, pair(at))?;
    post(inner, WM_LBUTTONDOWN, 1, pair(at))?;
    sleep(Duration::from_millis(40));
    post(inner, WM_LBUTTONUP, 0, pair(at))
}

/// All text in a text box, if it can be read.
fn content(e: &IUIAutomationElement) -> Option<String> {
    unsafe {
        if let Some(t) = pattern::<IUIAutomationTextPattern>(e, UIA_TextPatternId) {
            return t.DocumentRange().and_then(|r| r.GetText(-1)).ok().map(|s| String::from_utf16_lossy(&s));
        }
        pattern::<IUIAutomationValuePattern>(e, UIA_ValuePatternId)?.CurrentValue().ok().map(|s| String::from_utf16_lossy(&s))
    }
}

/// Gives the front back to the user if something of ours took it. Returns that window.
fn hand_back(user: HWND, wait: Duration, behind: bool, ours: impl Fn(HWND) -> bool) -> Option<HWND> {
    let start = Instant::now();
    while start.elapsed() < wait {
        let now = screen::foreground();
        if now != user && !now.is_invalid() && !screen::is_ours(now) && ours(now) {
            if behind {
                send_back(now);
            }
            screen::may_activate();
            screen::activate(user);
            return Some(now);
        }
        sleep(Duration::from_millis(15));
    }
    None
}

/// Opens something, sends its window behind the others and starts working in it. `known` is in its title
/// if it can be a window that was open already.
fn open(desk: &Desk, known: Option<&str>, start: impl FnOnce() -> Result<()>) -> Result<String> {
    let (user, before) = (screen::foreground(), windows());
    start()?;
    let begun = Instant::now();
    let mut new = None;
    // Only what this opened. The user may switch to a window of their own meanwhile.
    while new.is_none() && begun.elapsed() < Duration::from_secs(8) {
        sleep(Duration::from_millis(15));
        new = windows().into_iter().map(|w| w.0).find(|w| !before.iter().any(|b| b.0 == *w));
        let front = screen::foreground();
        if new.is_none() && front != user && known.is_some_and(|k| screen::title(front).to_lowercase().contains(k)) {
            new = Some(front);
        }
    }
    let Some(w) = new else { return Ok("Nothing new showed up yet. Look with window set to its title".into()) };
    if w != user {
        send_back(w);
        // Some take the front a moment later, or again.
        hand_back(user, Duration::from_millis(1200), true, |n| n == w);
    }
    take(desk, w);
    Ok(format!("You now work in \"{}\"", clip(&screen::title(w), 80)))
}

/// Opens an app from the Start menu. `behind`: below what the user has open.
pub fn open_app(desk: Option<&Desk>, name: &str) -> Result<String> {
    use std::os::windows::process::CommandExt;
    let wanted = name.trim().to_lowercase();
    ensure!(!wanted.is_empty(), "name is missing");
    let list = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-StartApps | ForEach-Object { $_.Name + \"`t\" + $_.AppID }"])
        .creation_flags(crate::agent::NO_WINDOW)
        .output()?;
    let list = String::from_utf8_lossy(&list.stdout).to_string();
    let apps: Vec<(&str, &str)> = list.lines().filter_map(|l| l.trim().split_once('\t')).collect();
    let (_, id) = choose(&apps, &wanted).with_context(|| format!("the Start menu has no app called \"{name}\""))?;
    let start = || {
        std::process::Command::new("explorer").arg(format!("shell:AppsFolder\\{id}")).creation_flags(crate::agent::NO_WINDOW).spawn()?;
        Ok(())
    };
    match desk {
        Some(d) => open(d, Some(&wanted), start),
        None => start().map(|_| "Look to see it".into()),
    }
}
fn choose<'a>(apps: &[(&'a str, &'a str)], wanted: &str) -> Option<(&'a str, &'a str)> {
    let by = |f: &dyn Fn(&str) -> bool| apps.iter().filter(|a| f(&a.0.to_lowercase())).min_by_key(|a| a.0.len()).copied();
    by(&|n| n == wanted).or_else(|| by(&|n| n.starts_with(wanted))).or_else(|| by(&|n| n.contains(wanted)))
}

/// In a new browser window, so the tabs the user looks at stay as they are.
pub fn open_url(desk: &Desk, url: &str) -> Result<String> {
    use windows::Win32::UI::Shell::{ASSOCF_NONE, ASSOCSTR_EXECUTABLE, AssocQueryStringW};
    use windows::core::{PWSTR, w};
    ensure!(url.starts_with("https://") || url.starts_with("http://"), "only http and https links can be opened");
    let mut buf = [0u16; 1024];
    let mut n = buf.len() as u32;
    let found = unsafe { AssocQueryStringW(ASSOCF_NONE, ASSOCSTR_EXECUTABLE, w!("https"), None, Some(PWSTR(buf.as_mut_ptr())), &mut n) };
    let exe = String::from_utf16_lossy(&buf[..(n as usize).saturating_sub(1).min(buf.len())]);
    let name = exe.to_lowercase();
    let name = name.rsplit('\\').next().unwrap_or("");
    let flag = match name {
        "chrome.exe" | "msedge.exe" | "brave.exe" | "vivaldi.exe" | "opera.exe" => "--new-window",
        "firefox.exe" => "-new-window",
        _ => bail!("this browser can't open a page behind other windows. Use your web search, or tell the user"),
    };
    ensure!(found.is_ok(), "no browser was found");
    open(desk, None, || {
        std::process::Command::new(&exe).arg(flag).arg(url).spawn()?;
        Ok(())
    })
}

/// Single keys that a window takes as a message.
fn plain_key(keys: &str) -> Option<u16> {
    let known = ["enter", "tab", "esc", "backspace", "delete", "home", "end", "pageup", "pagedown", "up", "down", "left", "right", "space"];
    let k = keys.trim().to_lowercase();
    known.contains(&k.as_str()).then(|| screen::parse_keys(&k).ok()?.first().copied()).flatten()
}

/// One step without the mouse and keyboard. `behind`: in a window behind the user's own, or else on the screen they see.
pub fn step(app: &App, desk: &Desk, view: Option<View>, s: &Value, behind: bool) -> Result<String> {
    let tail = if behind { ", behind your windows" } else { "" };
    let get = |k: &str| s[k].as_str().unwrap_or("");
    let work = desk.lock().unwrap().with_context(|| format!("no window was picked yet. {HOW} Open are: {}", names()))?;
    let w = hwnd(work.window);
    ensure!(unsafe { IsWindow(Some(w)) }.as_bool(), "that window was closed. Look again");
    ensure!(rect(w) == work.at, "the window was moved or resized. Look again");
    let point = || -> Result<POINT> { view.context("call look first")?.to_screen(s["x"].as_f64().context("x is missing")?, s["y"].as_f64().context("y is missing")?) };
    let (risky, why) = (s["risky"].as_bool().unwrap_or(false), get("why"));
    let user = screen::foreground();
    let u = automation()?;
    let process = screen::process_name(w);
    let said = match get("do") {
        "click" => {
            let p = point()?;
            let find = || {
                // Asking what is at a point is much faster, but only finds what is on top.
                let top = if !behind && screen::window_at(p) == w { unsafe { u.ElementFromPoint(p) }.ok() } else { None };
                top.map_or_else(|| control(&u, w, p), Ok).map(|e| screen::describe_with(e, &u, w))
            };
            let (e, c) = find()?;
            let (button, clicks) = (s["button"].as_str().unwrap_or("left"), s["clicks"].as_u64().unwrap_or(1));
            let label = if c.name.trim().is_empty() { get("target") } else { &c.name };
            let what = format!("{} \"{}\" {}{tail}", if button == "right" { "Right-click" } else { "Click" }, clip(label, 80), place(&c));
            let verdict = if button == "right" && !risky { Verdict::Go } else { risk::click(&c, get("target"), risky, why) };
            if permit(app, verdict, &what)? {
                ensure!(same(&find()?.1, &c), "the window changed while waiting, so the click was not made");
            }
            let editing = matches!(c.kind, Kind::Edit | Kind::Document);
            if let Some(k) = desk.lock().unwrap().as_mut() {
                (k.spot, k.lost, k.owed) = (editing.then_some(p), !editing, false);
            }
            if c.kind == Kind::Edit && button == "left" && clicks == 1 && takes_text(&e) {
                if let Some(k) = desk.lock().unwrap().as_mut() {
                    k.owed = true;
                }
                return Ok(format!("{what}. Ready to type in it, though no cursor shows"));
            }
            if editing || button != "left" || clicks > 1 || !press(&e) {
                let (inner, at) = child(w, p);
                let (down, up, held) = match button {
                    "left" => (WM_LBUTTONDOWN, WM_LBUTTONUP, 1),
                    "right" => (WM_RBUTTONDOWN, WM_RBUTTONUP, 2),
                    b => bail!("the {b} button can't be used behind other windows"),
                };
                post(inner, WM_MOUSEMOVE, 0, pair(at))?;
                for i in 0..clicks.clamp(1, 3) {
                    post(inner, if i == 1 && button == "left" { WM_LBUTTONDBLCLK } else { down }, held, pair(at))?;
                    sleep(Duration::from_millis(40));
                    post(inner, up, 0, pair(at))?;
                }
                let more = if behind { "" } else { ". If nothing changed, do it again with real set to true" };
                if !editing { format!("{what}. Sent as a message, which some apps ignore, so check that it worked{more}") } else { what }
            } else {
                what
            }
        }
        "scroll" => {
            let p = point()?;
            let n = s["amount"].as_i64().unwrap_or(3).clamp(-30, 30) as i32;
            post(child(w, p).0, WM_MOUSEWHEEL, (((-n * 120) as i16 as u16 as usize) << 16) as _, pair(p))?;
            format!("Scrolled {}", if n >= 0 { "down" } else { "up" })
        }
        kind @ ("type" | "key") => {
            let key = if kind == "key" {
                ensure!(s["ms"].is_null(), "keys can't be held behind other windows. {HOW}");
                Some(plain_key(get("keys")).with_context(|| format!("{} does not work behind other windows. {HOW}", get("keys")))?)
            } else {
                None
            };
            ensure!(key.is_some() || !work.lost, "click the text box first");
            let find = || -> Result<(IUIAutomationElement, Control)> {
                let e = match work.spot {
                    Some(p) => control(&u, w, p)?,
                    // Where typing would go in a window that was just opened.
                    None => unsafe {
                        let of = |t: UIA_CONTROLTYPE_ID| u.CreatePropertyCondition(UIA_ControlTypePropertyId, &windows::Win32::System::Variant::VARIANT::from(t.0));
                        let root = u.ElementFromHandle(w)?;
                        let boxes = u.CreateOrCondition(&of(UIA_DocumentControlTypeId)?, &of(UIA_EditControlTypeId)?)?;
                        match root.FindFirst(TreeScope_Descendants, &boxes) {
                            Ok(e) => e,
                            Err(_) if key.is_some() => root,
                            Err(_) => bail!("click the text box first"),
                        }
                    },
                };
                Ok(screen::describe_with(e, &u, w))
            };
            let (e, mut c) = find()?;
            // Messages go to whatever has the cursor in that window, so never while that is a password box.
            c.password |= unsafe {
                let yes = windows::Win32::System::Variant::VARIANT::from(true);
                let both = u.CreateAndCondition(&u.CreatePropertyCondition(UIA_IsPasswordPropertyId, &yes)?, &u.CreatePropertyCondition(UIA_HasKeyboardFocusPropertyId, &yes)?)?;
                u.ElementFromHandle(w)?.FindFirst(TreeScope_Descendants, &both).is_ok()
            };
            let t = get("text");
            let (what, verdict) = match key {
                Some(_) => (format!("Press {} {}{tail}", get("keys"), place(&c)), risk::key(&c, get("keys"), risky, why)),
                None => (format!("Type \"{}\" {}{tail}", clip(t, 300), place(&c)), risk::typing(&c, t, risky, why)),
            };
            if permit(app, verdict, &what)? {
                ensure!(same(&find()?.1, &c), "the window changed while waiting, so nothing was typed");
            }
            let own = unsafe { e.CurrentNativeWindowHandle() }.unwrap_or_default();
            let r = unsafe { e.CurrentBoundingRectangle() }.unwrap_or_default();
            let to = if own.is_invalid() { child(w, work.spot.unwrap_or(POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 })).0 } else { own };
            let classic = screen::class(to).to_lowercase().contains("edit");
            if let (true, false, Some(p)) = (work.owed, classic, work.spot) {
                let value = pattern::<IUIAutomationValuePattern>(&e, UIA_ValuePatternId).is_some();
                // Such a window sends keys to whatever was clicked last. Several lines come as keys too.
                if key.is_some() || !value || t.contains('\n') {
                    tap(w, p)?;
                    sleep(Duration::from_millis(80));
                    if let Some(k) = desk.lock().unwrap().as_mut() {
                        k.owed = false;
                    }
                }
            }
            if let Some(vk) = key {
                post(to, WM_KEYDOWN, vk as usize, 1)?;
                sleep(Duration::from_millis(30));
                post(to, WM_KEYUP, vk as usize, 0xC000_0001u32 as i32 as isize)?;
                if matches!(get("keys").trim().to_lowercase().as_str(), "tab" | "enter") && !matches!(c.kind, Kind::Document)
                    && let Some(k) = desk.lock().unwrap().as_mut()
                {
                    (k.spot, k.lost) = (None, true);
                }
                what
            } else {
                let before = content(&e);
                let value = pattern::<IUIAutomationValuePattern>(&e, UIA_ValuePatternId).filter(|v| !classic && !t.contains('\n') && unsafe { v.CurrentIsReadOnly() }.is_ok_and(|r| !r.as_bool()));
                let set = value.is_some_and(|v| unsafe { v.CurrentValue().and_then(|old| v.SetValue(&BSTR::from(format!("{}{t}", String::from_utf16_lossy(&old))))) }.is_ok());
                if !set {
                    for unit in t.replace("\r\n", "\n").replace('\n', "\r").encode_utf16() {
                        ensure!(!app.stopped(), "stopped by the user");
                        post(to, WM_CHAR, unit as usize, 1)?;
                        sleep(Duration::from_millis(3));
                    }
                }
                // Not every app takes text this way, so see whether it arrived.
                let begun = Instant::now();
                let mut now = content(&e);
                while now == before && begun.elapsed() < Duration::from_millis(700) {
                    sleep(Duration::from_millis(40));
                    now = content(&e);
                }
                ensure!(before.is_none() || now != before, "the text did not arrive. This app may not take text this way{}", if behind { "" } else { ". Do it again with real set to true" });
                if before.is_none() { format!("{what}. Check that it arrived") } else { what }
            }
        }
        other => bail!("{other} does not work behind other windows. {HOW}"),
    };
    // A dialog or the window itself may have come to the front.
    // On the screen both see, only if the user is busy in their own window.
    if behind || (user != w && screen::user_idle() < Duration::from_secs(5)) {
        hand_back(user, Duration::from_millis(250), behind, |n| screen::process_name(n) == process);
    }
    Ok(said)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_apps_and_keys() {
        let apps = [("Notepad++", "a"), ("Notepad", "b"), ("Sticky Notes", "c")];
        assert_eq!(choose(&apps, "notepad").unwrap().1, "b");
        assert_eq!(choose(&apps, "notes").unwrap().1, "c");
        assert!(choose(&apps, "paint").is_none());
        assert_eq!(plain_key("Enter"), Some(0x0D));
        assert!(plain_key("ctrl+s").is_none() && plain_key("w").is_none() && plain_key("win").is_none());
        assert_eq!(pair(POINT { x: 5, y: -1 }), 0xFFFF_0005);
    }
}
