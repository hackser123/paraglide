//! Claude's own pointer: a small picture that floats above everything and lets clicks through.
//!
//! Windows has only one real mouse. To click, `borrow` moves it for a moment and puts it back.

use crate::screen::cursor;
use anyhow::{Result, ensure};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::thread::sleep;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

const SIZE: i32 = 72;
/// Where the tip of the arrow is in the picture.
const TIP: i32 = 24;

static WINDOW: AtomicIsize = AtomicIsize::new(0);
static AT: Mutex<Option<(i32, i32)>> = Mutex::new(None);
/// How long the pointer takes to travel, in milliseconds.
pub static TRAVEL: AtomicU64 = AtomicU64::new(180);
/// While reacting, every millisecond counts: no travel, and hardly any wait for the mouse.
pub static QUICK: AtomicBool = AtomicBool::new(false);

pub fn quick() -> bool {
    QUICK.load(Ordering::Relaxed)
}

fn at() -> MutexGuard<'static, Option<(i32, i32)>> {
    AT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Creates the pointer, hidden, on a thread of its own.
pub fn start() {
    std::thread::spawn(|| unsafe {
        let style = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let Ok(win) = CreateWindowExW(style, w!("STATIC"), w!("Paraglide pointer"), WS_POPUP, 0, 0, SIZE, SIZE, None, None, None, None)
        else {
            return;
        };
        draw(win, 0.0, None);
        WINDOW.store(win.0 as isize, Ordering::SeqCst);
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            DispatchMessageW(&m);
        }
    });
}

fn window() -> Option<HWND> {
    let w = WINDOW.load(Ordering::SeqCst);
    (w != 0).then_some(HWND(w as *mut c_void))
}

/// The colour at one spot of the picture, as red, green, blue and opacity.
fn shade(x: f32, y: f32, ring: Option<(f32, f32)>) -> [f32; 4] {
    const ARROW: [(f32, f32); 7] = [(0.0, 0.0), (0.0, 25.0), (6.0, 19.5), (10.5, 29.0), (15.0, 27.0), (10.5, 17.5), (18.5, 17.5)];
    let (mut inside, mut edge) = (false, f32::MAX);
    for i in 0..ARROW.len() {
        let ((ax, ay), (bx, by)) = (ARROW[i], ARROW[(i + 1) % ARROW.len()]);
        if (ay > y) != (by > y) && x < (bx - ax) * (y - ay) / (by - ay) + ax {
            inside = !inside;
        }
        let (dx, dy) = (bx - ax, by - ay);
        let t = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
        edge = edge.min((x - ax - t * dx).hypot(y - ay - t * dy));
    }
    if inside {
        return [217.0, 119.0, 87.0, 1.0];
    }
    if edge < 2.2 {
        return [255.0, 255.0, 255.0, 1.0];
    }
    if let Some((radius, seen)) = ring
        && (x.hypot(y) - radius).abs() < 2.0
    {
        return [217.0, 119.0, 87.0, seen];
    }
    [0.0; 4]
}

/// `ring` is the size and the opacity of the ring that shows a click.
fn picture(ring: Option<(f32, f32)>) -> Vec<u8> {
    let mut px = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            // Average of 16 spots per pixel, for smooth edges.
            let mut sum = [0.0f32; 4];
            for i in 0..16 {
                let (fx, fy) = ((i % 4) as f32 / 4.0 + 0.125, (i / 4) as f32 / 4.0 + 0.125);
                let [r, g, b, a] = shade((x - TIP) as f32 + fx, (y - TIP) as f32 + fy, ring);
                for (s, v) in sum.iter_mut().zip([b * a, g * a, r * a, 255.0 * a]) {
                    *s += v / 16.0;
                }
            }
            px.extend(sum.map(|v| v as u8));
        }
    }
    px
}

/// How the pointer looks now: its opacity, and the ring.
static LOOK: Mutex<(f32, Option<(f32, f32)>)> = Mutex::new((0.0, None));
/// Goes up when the pointer starts to fade in or out, which ends the fade before it.
static FADE: AtomicU64 = AtomicU64::new(0);

/// Changes the look and shows it.
fn change(f: impl FnOnce(&mut (f32, Option<(f32, f32)>))) {
    let mut look = LOOK.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut look);
    if let Some(w) = window() {
        draw(w, look.0, look.1);
    }
}

/// Fades the pointer in or out.
fn fade(show: bool) {
    let mine = FADE.fetch_add(1, Ordering::SeqCst) + 1;
    std::thread::spawn(move || {
        loop {
            let mut done = false;
            if FADE.load(Ordering::SeqCst) != mine {
                return;
            }
            change(|l| {
                l.0 = (l.0 + if show { 0.12 } else { -0.09 }).clamp(0.0, 1.0);
                done = l.0 == if show { 1.0 } else { 0.0 };
            });
            if done {
                break;
            }
            sleep(Duration::from_millis(12));
        }
        if let Some(w) = window().filter(|_| !show && FADE.load(Ordering::SeqCst) == mine) {
            let _ = unsafe { ShowWindowAsync(w, SW_HIDE) };
        }
    });
}

fn draw(win: HWND, seen: f32, ring: Option<(f32, f32)>) {
    static PLAIN: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    let ringed = ring.map(|r| picture(Some(r)));
    let px = ringed.as_ref().unwrap_or_else(|| PLAIN.get_or_init(|| picture(None)));
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = SIZE;
        info.bmiHeader.biHeight = -SIZE;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        let mut bits: *mut c_void = std::ptr::null_mut();
        if let Ok(bmp) = CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u8, px.len());
            let old = SelectObject(mem, bmp.into());
            let (size, from) = (SIZE { cx: self::SIZE, cy: self::SIZE }, POINT::default());
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, SourceConstantAlpha: (seen * 255.0) as u8, AlphaFormat: AC_SRC_ALPHA as u8, ..Default::default() };
            let _ = UpdateLayeredWindow(win, None, None, Some(&size), Some(mem), Some(&from), COLORREF(0), Some(&blend), ULW_ALPHA);
            SelectObject(mem, old);
            let _ = DeleteObject(bmp.into());
        }
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
    }
}

fn put(x: i32, y: i32) {
    if let Some(w) = window() {
        let flags = SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_ASYNCWINDOWPOS;
        unsafe {
            let _ = SetWindowPos(w, Some(HWND_TOPMOST), x - TIP, y - TIP, 0, 0, flags);
        }
    }
    if at().replace((x, y)).is_none() {
        fade(true);
    }
}

/// Hides Claude's pointer when it is done.
pub fn hide() {
    if at().take().is_some() {
        fade(false);
    }
}

/// Moves Claude's pointer smoothly. The user's mouse stays where it is.
pub fn glide(to: POINT) {
    if quick() {
        return put(to.x, to.y);
    }
    let from = *at();
    let (fx, fy) = from.unwrap_or_else(|| {
        let c = cursor();
        (c.x, c.y)
    });
    let steps = (TRAVEL.load(Ordering::Relaxed) / 10).max(1);
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        let t = t * t * (3.0 - 2.0 * t);
        let mid = |a: i32, b: i32| a + ((b - a) as f64 * t).round() as i32;
        put(mid(fx, to.x), mid(fy, to.y));
        sleep(Duration::from_millis(10));
    }
}

/// Shows a ring that spreads from the tip while `f` runs.
pub fn pressed<T>(f: impl FnOnce() -> T) -> T {
    std::thread::spawn(|| {
        for i in 0..=12 {
            let t = i as f32 / 12.0;
            change(|l| l.1 = (t < 1.0).then_some((7.0 + 14.0 * t * (2.0 - t), 0.95 * (1.0 - t * t))));
            sleep(Duration::from_millis(16));
        }
    });
    f()
}

/// Uses the real mouse for a moment, then puts it back where the user had it.
pub fn borrow<T>(stop: impl Fn() -> bool, f: impl FnOnce() -> Result<T>) -> Result<T> {
    // Never grab it mid-movement or while the user holds a button.
    let start = Instant::now();
    let (mut last, mut still) = (cursor(), Instant::now());
    while still.elapsed() < Duration::from_millis(if quick() { 15 } else { 120 }) {
        ensure!(!stop(), "stopped by the user");
        ensure!(start.elapsed() < Duration::from_secs(20), "the user is busy with the mouse. Wait, then look again");
        sleep(Duration::from_millis(5));
        let held = [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].iter().any(|k| unsafe { GetAsyncKeyState(k.0 as i32) } < 0);
        let now = cursor();
        if held || now != last {
            (last, still) = (now, Instant::now());
        }
    }
    let r = f();
    // Some apps check where the mouse is just after the click.
    sleep(Duration::from_millis(if quick() { 20 } else { 60 }));
    unsafe {
        let _ = SetCursorPos(last.x, last.y);
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picture_has_an_arrow_with_its_tip_in_place() {
        let px = picture(None);
        let alpha = |x: i32, y: i32| px[((y * SIZE + x) * 4 + 3) as usize];
        assert_eq!(alpha(TIP + 3, TIP + 9), 255);
        assert_eq!(alpha(2, 2), 0);
        assert_eq!(alpha(TIP + 17, TIP), 0);
        assert!(picture(Some((17.0, 0.9)))[((TIP * SIZE + TIP + 17) * 4 + 3) as usize] > 100);
    }
}
