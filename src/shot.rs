//! Lets screen shares and recordings show Paraglide, but not the AI's own screenshots.
//!
//! Windows can only hide a window from every capture or from none. So our windows show, and are hidden
//! just for the moment a screenshot is taken.

use crate::screen;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::sleep;
use std::time::Duration;
use windows::Win32::Graphics::Dwm::DwmFlush;

/// Whether the user wants Paraglide to show in screen shares.
static SHARED: AtomicBool = AtomicBool::new(false);
/// How many screenshots are being taken.
static HIDING: AtomicUsize = AtomicUsize::new(0);
/// Only one at a time may hide or show the windows.
static TURN: Mutex<()> = Mutex::new(());

pub fn shared() -> bool {
    SHARED.load(Ordering::SeqCst)
}
pub fn share(on: bool) {
    if SHARED.swap(on, Ordering::SeqCst) != on {
        screen::hide_from_capture();
    }
}
/// True while other programs can capture our windows.
pub fn visible() -> bool {
    shared() && HIDING.load(Ordering::SeqCst) == 0
}

/// Our windows stay out of every capture while this exists.
pub struct Hidden(());

pub fn hide() -> Hidden {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    if HIDING.fetch_add(1, Ordering::SeqCst) == 0 && shared() {
        screen::hide_from_capture();
        // It counts from the next picture Windows puts together.
        for _ in 0..2 {
            if unsafe { DwmFlush() }.is_err() {
                sleep(Duration::from_millis(17));
            }
        }
    }
    Hidden(())
}

impl Drop for Hidden {
    fn drop(&mut self) {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        if HIDING.fetch_sub(1, Ordering::SeqCst) == 1 && shared() {
            screen::hide_from_capture();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use windows::Win32::Foundation::*;
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::w;

    /// Shows a small pink window for a few seconds.
    #[test]
    #[ignore = "shows a small window on the real screen"]
    fn only_our_own_screenshots_leave_us_out() {
        screen::dpi_aware();
        std::thread::spawn(|| unsafe {
            let style = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            let win = CreateWindowExW(style, w!("STATIC"), w!("pink"), WS_POPUP, 40, 40, 60, 60, None, None, None, None).unwrap();
            let _ = SetLayeredWindowAttributes(win, COLORREF(0), 255, LWA_ALPHA);
            let _ = ShowWindow(win, SW_SHOWNOACTIVATE);
            let dc = GetDC(Some(win));
            let brush = CreateSolidBrush(COLORREF(0xFF00FF));
            let mut m = MSG::default();
            loop {
                FillRect(dc, &RECT { left: 0, top: 0, right: 60, bottom: 60 }, brush);
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&m);
                }
                sleep(Duration::from_millis(20));
            }
        });
        // The app does this all the time, also in the middle of a screenshot.
        std::thread::spawn(|| {
            loop {
                screen::hide_from_capture();
                sleep(Duration::from_millis(7));
            }
        });
        let r = RECT { left: 40, top: 40, right: 100, bottom: 100 };
        let pink = |px: &[u8]| px.chunks_exact(4).filter(|p| p[0] > 250 && p[1] < 5 && p[2] > 250).count();
        share(true);
        sleep(Duration::from_millis(500));
        assert!(pink(&screen::as_shared(r).unwrap()) > 3000);
        let (mut most, mut worst, mut back) = (0, Duration::ZERO, 0);
        for _ in 0..60 {
            let start = Instant::now();
            most = most.max(pink(&screen::grab(r).unwrap()));
            worst = worst.max(start.elapsed());
            sleep(Duration::from_millis(40));
            back += (pink(&screen::as_shared(r).unwrap()) > 3000) as usize;
        }
        println!("pink the AI saw in 60 screenshots: {most}, slowest {worst:?}, shown again after 40 ms: {back} of 60");
        assert_eq!(most, 0);
        assert!(back >= 57);
        {
            let _hidden = hide();
            let start = Instant::now();
            let seen = (0..200).map(|_| pink(&screen::grab(r).unwrap())).max();
            println!("while reacting: saw {seen:?}, {:?} each", start.elapsed() / 200);
            assert_eq!(seen, Some(0));
        }
        // Switched off, everyone else misses us too.
        share(false);
        sleep(Duration::from_millis(100));
        assert_eq!(pink(&screen::as_shared(r).unwrap()), 0);
    }
}
