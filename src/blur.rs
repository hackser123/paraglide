//! The frosted glass behind the bubbles: a small, blurred copy of what is under the window.
//!
//! The window is hidden while the copy is made, so it shows only what is behind it.

use crate::screen;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows::Win32::Foundation::RECT;

/// How many screen pixels become one pixel of the copy.
const SHRINK: usize = 4;

pub struct Glass {
    pub width: usize,
    pub height: usize,
    pub rgb: Vec<u8>,
    /// The size of the area it covers, in screen pixels.
    pub covers: (f32, f32),
}

static AREA: Mutex<Option<RECT>> = Mutex::new(None);
static LATEST: Mutex<Option<Glass>> = Mutex::new(None);
static STARTED: AtomicBool = AtomicBool::new(false);

/// Says where the window is, or None while it is hidden.
pub fn watch(area: Option<RECT>, changed: impl Fn() + Send + 'static) {
    *AREA.lock().unwrap() = area;
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(move || {
        // A window that can be photographed would end up in its own blur.
        let mut kept = None;
        while !screen::photo_time() {
            if crate::shot::shared() {
                still(&mut kept, &changed);
                std::thread::sleep(Duration::from_millis(40));
                continue;
            }
            let area = *AREA.lock().unwrap();
            if let Some(r) = area
                && let Ok(px) = screen::grab(r)
            {
                *LATEST.lock().unwrap() = Some(frost(&px, (r.right - r.left) as usize, (r.bottom - r.top) as usize));
                changed();
            }
            std::thread::sleep(Duration::from_millis(70));
        }
    });
}

/// The whole screen behind the window, what was in front then, and when.
type Kept = (RECT, Vec<u8>, (isize, String), std::time::Instant, RECT);

/// While Paraglide shows in screen shares, each copy makes it blink there. So the glass keeps one copy
/// of the screen until another window comes to the front.
fn still(kept: &mut Option<Kept>, changed: &impl Fn()) {
    let Some(r) = *AREA.lock().unwrap() else { return };
    let Some(screen) = screen::monitors().into_iter().find(|m| r.left < m.right && r.right > m.left && r.top < m.bottom && r.bottom > m.top) else { return };
    let w = screen::foreground();
    let front = if screen::is_ours(w) { None } else { Some((w.0 as isize, screen::title(w))) };
    let fits = kept.as_ref().is_some_and(|k| k.0 == screen && (k.3.elapsed().as_secs() < 2 || front.as_ref().is_none_or(|f| *f == k.2)));
    if !fits {
        let Ok(px) = screen::grab(screen) else { return };
        *kept = Some((screen, px, front.unwrap_or_default(), std::time::Instant::now(), RECT::default()));
    }
    let Some(k) = kept else { return };
    if k.4 == r {
        return;
    }
    k.4 = r;
    let (w, h, wide) = ((r.right - r.left) as usize, (r.bottom - r.top) as usize, screen.right - screen.left);
    let mut px = Vec::with_capacity(w * h * 4);
    for y in r.top..r.bottom {
        for x in r.left..r.right {
            // Where the window sticks out, the edge goes on.
            let (x, y) = (x.clamp(screen.left, screen.right - 1) - screen.left, y.clamp(screen.top, screen.bottom - 1) - screen.top);
            let i = ((y * wide + x) * 4) as usize;
            px.extend_from_slice(&k.1[i..i + 4]);
        }
    }
    *LATEST.lock().unwrap() = Some(frost(&px, w, h));
    changed();
}

pub fn latest() -> Option<Glass> {
    LATEST.lock().unwrap().take()
}

/// Shrinks a picture (blue, green, red, unused) and smooths it.
fn frost(px: &[u8], w: usize, h: usize) -> Glass {
    let (sw, sh) = (w.div_ceil(SHRINK).max(1), h.div_ceil(SHRINK).max(1));
    let mut small = vec![[0f32; 3]; sw * sh];
    for y in 0..sh {
        for x in 0..sw {
            let (mut sum, mut n) = ([0f32; 3], 0f32);
            for yy in (y * SHRINK..((y + 1) * SHRINK).min(h)).step_by(2) {
                for xx in (x * SHRINK..((x + 1) * SHRINK).min(w)).step_by(2) {
                    let i = (yy * w + xx) * 4;
                    for c in 0..3 {
                        sum[c] += px[i + 2 - c] as f32;
                    }
                    n += 1.0;
                }
            }
            small[y * sw + x] = sum.map(|v| v / n.max(1.0));
        }
    }
    for _ in 0..2 {
        small = smooth(&small, sw, sh, 1, 0);
        small = smooth(&small, sw, sh, 0, 1);
    }
    // Glass makes colours a little richer.
    let rgb = small
        .iter()
        .flat_map(|p| {
            let grey = p[0] * 0.21 + p[1] * 0.72 + p[2] * 0.07;
            p.map(|v| (grey + (v - grey) * 1.35).clamp(0.0, 255.0) as u8)
        })
        .collect();
    Glass { width: sw, height: sh, rgb, covers: (w as f32, h as f32) }
}

fn smooth(p: &[[f32; 3]], w: usize, h: usize, dx: i32, dy: i32) -> Vec<[f32; 3]> {
    let mut out = Vec::with_capacity(p.len());
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let mut s = [0f32; 3];
            for k in -2..=2 {
                let (xx, yy) = ((x + k * dx).clamp(0, w as i32 - 1), (y + k * dy).clamp(0, h as i32 - 1));
                for c in 0..3 {
                    s[c] += p[yy as usize * w + xx as usize][c] / 5.0;
                }
            }
            out.push(s);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blurs_and_keeps_colours_in_order() {
        // Left half red, right half blue.
        let (w, h) = (161, 83);
        let px: Vec<u8> = (0..w * h).flat_map(|i| if i % w < w / 2 { [0, 0, 255, 0] } else { [255, 0, 0, 0] }).collect();
        let g = frost(&px, w, h);
        assert_eq!((g.width, g.height, g.rgb.len()), (41, 21, 41 * 21 * 3));
        let at = |x: usize| &g.rgb[(10 * g.width + x) * 3..][..3];
        assert!(at(0)[0] > 250 && at(0)[2] < 5);
        assert!(at(40)[2] > 250 && at(40)[0] < 5);
        assert!((40..220).contains(&at(20)[0]), "{:?}", at(20));
    }

    #[test]
    #[ignore = "reads the real screen"]
    fn is_cheap() {
        let r = RECT { left: 100, top: 100, right: 463, bottom: 443 };
        let start = std::time::Instant::now();
        for _ in 0..20 {
            frost(&screen::grab(r).unwrap(), 363, 343);
        }
        let each = start.elapsed() / 20;
        println!("one blur takes {each:?}");
        assert!(each < Duration::from_millis(50));
    }
}
