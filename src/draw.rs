//! Drawings on top of the screen: arrows, circles, lines and labels that let every click through.
//!
//! They change nothing in the apps below, and go away by themselves.

use crate::screen::{self, View};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::sleep;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

type P = (f32, f32);
/// How long a drawing takes to fade away.
const FADE: Duration = Duration::from_millis(260);
/// The dark edge around lines, so they show on any background.
const HALO: f32 = 2.5;

static WINDOW: AtomicIsize = AtomicIsize::new(0);
static ITEMS: Mutex<Vec<Item>> = Mutex::new(vec![]);

#[derive(Clone, Default)]
struct Shape {
    /// Lines through points on the desktop, drawn one after the other.
    lines: Vec<Vec<P>>,
    /// The inside is filled with this opacity.
    fill: f32,
    colour: [f32; 3],
    /// Half the width of the lines. 0 draws none.
    thick: f32,
    /// A label with its middle here, and the height of its letters.
    label: Option<(String, P, f32)>,
}

struct Item {
    shape: Shape,
    /// When it starts to be drawn, and how long that takes.
    born: Instant,
    takes: Duration,
    /// When it starts to fade.
    until: Instant,
    /// The finished picture, made once.
    done: Option<Arc<Sprite>>,
}

/// Pixels with their place on the desktop: blue, green, red and opacity, already multiplied by the opacity.
struct Sprite {
    left: i32,
    top: i32,
    w: i32,
    h: i32,
    px: Vec<u8>,
}

fn items() -> MutexGuard<'static, Vec<Item>> {
    ITEMS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Creates the layer, hidden, and keeps it up to date.
pub fn start() {
    std::thread::spawn(|| unsafe {
        let style = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let Ok(win) = CreateWindowExW(style, w!("STATIC"), w!("Paraglide drawing"), WS_POPUP, 0, 0, 1, 1, None, None, None, None) else { return };
        WINDOW.store(win.0 as isize, Ordering::SeqCst);
        std::thread::spawn(keep_drawing);
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            DispatchMessageW(&m);
        }
    });
}

/// True while something is drawn that is not fading yet.
pub fn showing() -> bool {
    let now = Instant::now();
    items().iter().any(|i| i.until > now)
}

/// Lets everything fade.
pub fn clear() {
    let now = Instant::now();
    for i in items().iter_mut() {
        i.until = i.until.min(now);
    }
}

fn keep_drawing() {
    let win = HWND(WINDOW.load(Ordering::SeqCst) as *mut c_void);
    let mut shown = false;
    loop {
        let now = Instant::now();
        let (mut parts, mut moving) = (vec![], false);
        {
            let mut all = items();
            let before = all.len();
            all.retain(|i| now < i.until + FADE);
            moving |= all.len() != before;
            for i in all.iter_mut() {
                let grown = now.saturating_duration_since(i.born).as_secs_f32() / i.takes.as_secs_f32();
                let seen = 1.0 - now.saturating_duration_since(i.until).as_secs_f32() / FADE.as_secs_f32();
                // One more round after it is finished, to show the finished one.
                moving |= i.done.is_none() || seen < 1.0;
                if grown >= 1.0 && i.done.is_none() {
                    i.done = Some(Arc::new(paint(&i.shape, 1.0)));
                }
                if grown > 0.0 {
                    parts.push((i.done.clone().ok_or_else(|| i.shape.clone()), grown, seen));
                }
            }
        }
        if moving && !parts.is_empty() {
            let parts: Vec<_> = parts.into_iter().map(|(s, grown, seen)| (s.unwrap_or_else(|s| Arc::new(paint(&s, grown * (2.0 - grown)))), seen)).collect();
            show(win, &parts);
            shown = true;
        } else if parts.is_empty() && shown {
            let _ = unsafe { ShowWindowAsync(win, SW_HIDE) };
            shown = false;
        }
        sleep(Duration::from_millis(if moving { 12 } else { 40 }));
    }
}

fn show(win: HWND, parts: &[(Arc<Sprite>, f32)]) {
    let left = parts.iter().map(|p| p.0.left).min().unwrap_or(0);
    let top = parts.iter().map(|p| p.0.top).min().unwrap_or(0);
    let w = parts.iter().map(|p| p.0.left + p.0.w).max().unwrap_or(0) - left;
    let h = parts.iter().map(|p| p.0.top + p.0.h).max().unwrap_or(0) - top;
    if w <= 0 || h <= 0 {
        return;
    }
    unsafe {
        let dc = GetDC(None);
        let mem = CreateCompatibleDC(Some(dc));
        let mut bits: *mut c_void = std::ptr::null_mut();
        if let Ok(bmp) = CreateDIBSection(Some(dc), &header(w, h), DIB_RGB_COLORS, &mut bits, None, 0) {
            // New ones are empty, and this is all of it.
            let px = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
            for (s, seen) in parts {
                blend(px, (left, top, w, h), s, *seen);
            }
            let old = SelectObject(mem, bmp.into());
            let (size, to, from) = (SIZE { cx: w, cy: h }, POINT { x: left, y: top }, POINT::default());
            let how = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8, ..Default::default() };
            let _ = UpdateLayeredWindow(win, None, Some(&to), Some(&size), Some(mem), Some(&from), COLORREF(0), Some(&how), ULW_ALPHA);
            SelectObject(mem, old);
            let _ = DeleteObject(bmp.into());
        }
        let _ = DeleteDC(mem);
        ReleaseDC(None, dc);
        if !IsWindowVisible(win).as_bool() {
            let _ = SetWindowPos(win, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_ASYNCWINDOWPOS);
        }
    }
}

fn header(w: i32, h: i32) -> BITMAPINFO {
    let mut info = BITMAPINFO::default();
    info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    (info.bmiHeader.biWidth, info.bmiHeader.biHeight) = (w, -h);
    (info.bmiHeader.biPlanes, info.bmiHeader.biBitCount) = (1, 32);
    info
}

/// Puts a picture over `px`, which shows `(left, top, w, h)` of the desktop.
fn blend(px: &mut [u8], (left, top, w, h): (i32, i32, i32, i32), s: &Sprite, seen: f32) {
    let seen = (seen.clamp(0.0, 1.0) * 256.0) as u32;
    for y in s.top.max(top)..(s.top + s.h).min(top + h) {
        for x in s.left.max(left)..(s.left + s.w).min(left + w) {
            let from = (((y - s.top) * s.w + x - s.left) * 4) as usize;
            let new = &s.px[from..from + 4];
            if new[3] == 0 {
                continue;
            }
            let to = (((y - top) * w + x - left) * 4) as usize;
            let rest = 255 - new[3] as u32 * seen / 256;
            for (o, n) in px[to..to + 4].iter_mut().zip(new) {
                *o = (*n as u32 * seen / 256 + *o as u32 * rest / 255).min(255) as u8;
            }
        }
    }
}

/// Draws the first part of a shape. `grown` goes from 0 to 1.
fn paint(s: &Shape, grown: f32) -> Sprite {
    let label = s.label.as_ref().and_then(|(t, at, size)| letters(t, *at, *size));
    let edge = s.thick + HALO + 1.0;
    let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    for p in s.lines.iter().flatten() {
        b = [b[0].min(p.0 - edge), b[1].min(p.1 - edge), b[2].max(p.0 + edge), b[3].max(p.1 + edge)];
    }
    if let Some(l) = &label {
        b = [b[0].min(l.left as f32), b[1].min(l.top as f32), b[2].max((l.left + l.w) as f32), b[3].max((l.top + l.h) as f32)];
    }
    if b[0] > b[2] {
        return Sprite { left: 0, top: 0, w: 0, h: 0, px: vec![] };
    }
    let (left, top) = (b[0].floor() as i32, b[1].floor() as i32);
    let (w, h) = (b[2].ceil() as i32 - left, b[3].ceil() as i32 - top);
    // How much of each pixel the line and its dark edge cover.
    let mut cover = vec![[0.0f32; 2]; (w * h) as usize];
    if s.thick > 0.0 {
        let total: f32 = s.lines.iter().map(|l| length(l)).sum();
        let mut left_over = total * grown;
        'lines: for l in &s.lines {
            for pair in l.windows(2) {
                let (a, mut b) = (pair[0], pair[1]);
                let long = (b.0 - a.0).hypot(b.1 - a.1);
                if long > left_over {
                    let t = left_over / long;
                    b = (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
                }
                // In short pieces, so only pixels near the line are looked at.
                let pieces = (long.min(left_over) / 30.0).ceil().max(1.0) as i32;
                let at = |i: i32| (a.0 + (b.0 - a.0) * i as f32 / pieces as f32 - left as f32, a.1 + (b.1 - a.1) * i as f32 / pieces as f32 - top as f32);
                for i in 0..pieces {
                    stroke(&mut cover, w, h, at(i), at(i + 1), s.thick);
                }
                left_over -= long;
                if left_over <= 0.0 {
                    break 'lines;
                }
            }
        }
    }
    let mut px = vec![0u8; (w * h * 4) as usize];
    for (o, [_, dark]) in px.chunks_exact_mut(4).zip(&cover) {
        if *dark > 0.0 {
            over(o, [0.0; 3], dark * 0.38);
        }
    }
    // Over the inner edge, which would look like a second ring.
    if s.fill > 0.0 {
        fill(&mut px, w, h, s, (left, top), s.fill * grown);
    }
    for (o, [ink, _]) in px.chunks_exact_mut(4).zip(&cover) {
        if *ink > 0.0 {
            over(o, s.colour, *ink);
        }
    }
    if let Some(l) = label {
        blend(&mut px, (left, top, w, h), &l, ((grown - 0.3) / 0.5).clamp(0.0, 1.0));
    }
    Sprite { left, top, w, h, px }
}

fn length(l: &[P]) -> f32 {
    l.windows(2).map(|p| (p[1].0 - p[0].0).hypot(p[1].1 - p[0].1)).sum()
}

fn over(o: &mut [u8], c: [f32; 3], a: f32) {
    for (o, c) in o.iter_mut().zip([c[2], c[1], c[0], 255.0]) {
        *o = (c * a + *o as f32 * (1.0 - a)).round() as u8;
    }
}

fn stroke(cover: &mut [[f32; 2]], w: i32, h: i32, a: P, b: P, thick: f32) {
    let edge = thick + HALO + 1.0;
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let long = (dx * dx + dy * dy).max(1e-6);
    let span = |a: f32, b: f32, most: i32| ((a.min(b) - edge).floor() as i32).clamp(0, most)..((a.max(b) + edge).ceil() as i32).clamp(0, most);
    for y in span(a.1, b.1, h) {
        for x in span(a.0, b.0, w) {
            let (px, py) = (x as f32 + 0.5 - a.0, y as f32 + 0.5 - a.1);
            let t = ((px * dx + py * dy) / long).clamp(0.0, 1.0);
            let d = (px - t * dx).hypot(py - t * dy);
            let c = &mut cover[(y * w + x) as usize];
            c[0] = c[0].max((thick + 0.5 - d).clamp(0.0, 1.0));
            c[1] = c[1].max(((thick + HALO - d) / HALO).clamp(0.0, 1.0));
        }
    }
}

fn fill(px: &mut [u8], w: i32, h: i32, s: &Shape, (left, top): (i32, i32), a: f32) {
    let Some(l) = s.lines.first() else { return };
    for y in 0..h {
        let at = (y + top) as f32 + 0.5;
        let mut cuts: Vec<f32> = (0..l.len())
            .filter_map(|i| {
                let (p, q) = (l[i], l[(i + 1) % l.len()]);
                ((p.1 > at) != (q.1 > at)).then(|| p.0 + (at - p.1) * (q.0 - p.0) / (q.1 - p.1) - left as f32)
            })
            .collect();
        cuts.sort_by(f32::total_cmp);
        for c in cuts.chunks_exact(2) {
            for x in (c[0].round() as i32).max(0)..(c[1].round() as i32).min(w) {
                let i = ((y * w + x) * 4) as usize;
                over(&mut px[i..i + 4], s.colour, a);
            }
        }
    }
}

/// White letters on a dark, rounded label, like the rest of Paraglide.
fn letters(text: &str, at: P, size: f32) -> Option<Sprite> {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() {
        return None;
    }
    unsafe {
        let dc = GetDC(None);
        let mem = CreateCompatibleDC(Some(dc));
        let font = CreateFontW(-(size as i32), 0, 0, 0, 600, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, ANTIALIASED_QUALITY, 0, w!("Segoe UI"));
        let old_font = SelectObject(mem, font.into());
        let mut r = RECT { right: (size * 22.0) as i32, ..Default::default() };
        let how = DT_WORDBREAK | DT_NOPREFIX | DT_CENTER;
        DrawTextW(mem, &mut wide, &mut r, how | DT_CALCRECT);
        let (x, y) = ((size * 0.6) as i32, (size * 0.32) as i32);
        let (w, h) = (r.right + 2 * x, r.bottom + 2 * y);
        let mut out = None;
        let mut bits: *mut c_void = std::ptr::null_mut();
        if let Ok(bmp) = CreateDIBSection(Some(dc), &header(w, h), DIB_RGB_COLORS, &mut bits, None, 0) {
            let old = SelectObject(mem, bmp.into());
            SetBkMode(mem, TRANSPARENT);
            SetTextColor(mem, COLORREF(0xFF_FFFF));
            let mut to = RECT { left: x, top: y, right: x + r.right, bottom: y + r.bottom };
            DrawTextW(mem, &mut wide, &mut to, how);
            let _ = GdiFlush();
            let drawn = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize);
            let round = (h as f32 / 2.0).min(size * 0.85);
            let mut px = vec![0u8; drawn.len()];
            for (i, (o, d)) in px.chunks_exact_mut(4).zip(drawn.chunks_exact(4)).enumerate() {
                let (px, py) = ((i as i32 % w) as f32 + 0.5, (i as i32 / w) as f32 + 0.5);
                // How far outside the inner rectangle whose corners are the middles of the round ones.
                let out = |p: f32, most: f32| (round - p).max(p - (most - round)).max(0.0);
                let inside = (round + 0.5 - out(px, w as f32).hypot(out(py, h as f32))).clamp(0.0, 1.0);
                over(o, [22.0, 22.0, 24.0], inside * 0.86);
                over(o, [252.0; 3], d[1] as f32 / 255.0);
            }
            out = Some(Sprite { left: (at.0 - w as f32 / 2.0) as i32, top: (at.1 - h as f32 / 2.0) as i32, w, h, px });
            SelectObject(mem, old);
            let _ = DeleteObject(bmp.into());
        }
        SelectObject(mem, old_font);
        let _ = DeleteObject(font.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, dc);
        out
    }
}

/// A smooth line through all the points.
fn smooth(p: &[P]) -> Vec<P> {
    if p.len() < 3 {
        return p.to_vec();
    }
    let closed = p[0] == p[p.len() - 1];
    let n = p.len() as i32;
    let get = |i: i32| {
        if closed { p[i.rem_euclid(n - 1) as usize] } else { p[i.clamp(0, n - 1) as usize] }
    };
    let mut out = vec![p[0]];
    for i in 0..n - 1 {
        let (a, b, c, d) = (get(i - 1), get(i), get(i + 1), get(i + 2));
        let mix = |a: f32, b: f32, c: f32, d: f32, t: f32| 0.5 * (2.0 * b + (c - a) * t + (2.0 * a - 5.0 * b + 4.0 * c - d) * t * t + (3.0 * b - a - 3.0 * c + d) * t * t * t);
        for k in 1..=10 {
            let t = k as f32 / 10.0;
            out.push((mix(a.0, b.0, c.0, d.0, t), mix(a.1, b.1, c.1, d.1, t)));
        }
    }
    out
}

fn colour(name: &str) -> Result<[f32; 3]> {
    let hex = match name.trim().to_lowercase().as_str() {
        "" | "coral" => "d97757".into(),
        "red" => "ff3b30".into(),
        "orange" => "ff9500".into(),
        "yellow" => "ffd60a".into(),
        "green" => "34c759".into(),
        "blue" => "2f8cff".into(),
        "purple" => "af52de".into(),
        "pink" => "ff5fa2".into(),
        "white" => "ffffff".into(),
        "black" => "101012".into(),
        "brown" => "8e6240".into(),
        "gray" | "grey" => "8e8e93".into(),
        h => h.trim_start_matches('#').to_string(),
    };
    ensure!(hex.len() == 6 && hex.is_ascii(), "{name} is not a colour. Use one such as '#ff8800'");
    let n = u32::from_str_radix(&hex, 16).with_context(|| format!("{name} is not a colour. Use one such as '#ff8800'"))?;
    Ok([(n >> 16) as f32, (n >> 8 & 255) as f32, (n & 255) as f32])
}

/// The points of a shape, also if they come as text, as {x, y}, in one row, or as a place and a size.
fn points(s: &Value, kind: &str, v: View) -> Result<Vec<(f64, f64)>> {
    let read = s["points"].as_str().and_then(|t| serde_json::from_str::<Value>(t).ok());
    let given = read.as_ref().unwrap_or(&s["points"]);
    let solid = ["box", "circle", "highlight", "triangle"].contains(&kind);
    let Some(list) = given.as_array().filter(|l| !l.is_empty()) else {
        let n = |k: &str| s[k].as_f64();
        ensure!(solid || kind == "text", "points is missing");
        // Nothing said about the place means the middle of the screen.
        let wide = n("w").or(n("width").filter(|w| *w > 20.0)).unwrap_or(200.0);
        let high = n("h").or(n("height")).unwrap_or(wide);
        let (w, h) = if solid { (wide, high) } else { (0.0, 0.0) };
        let (x, y) = (n("x").unwrap_or((v.shown_w as f64 - w) / 2.0), n("y").unwrap_or((v.shown_h as f64 - h) / 2.0));
        return Ok(if solid { vec![(x, y), (x + w, y + h)] } else { vec![(x, y)] });
    };
    if list.iter().all(Value::is_number) && list.len() % 2 == 0 {
        return Ok(list.chunks_exact(2).filter_map(|c| Some((c[0].as_f64()?, c[1].as_f64()?))).collect());
    }
    let one = |q: &Value| Some((q[0].as_f64().or(q["x"].as_f64())?, q[1].as_f64().or(q["y"].as_f64())?));
    list.iter().map(|q| one(q).context("each point is [x, y]")).collect()
}

fn shape(s: &Value, v: View) -> Result<Shape> {
    let scale = v.width as f32 / v.shown_w as f32;
    // Small models call things by other names.
    let kind = s["shape"].as_str().unwrap_or("").trim().to_lowercase();
    let kind = match kind.as_str() {
        "square" | "rectangle" | "rect" => "box",
        "ellipse" | "oval" | "ring" | "dot" => "circle",
        "label" => "text",
        "curve" | "freehand" | "polyline" => "path",
        k => k,
    };
    let mut p: Vec<P> = vec![];
    for (x, y) in points(s, kind, v)? {
        // Shapes may stick out a little.
        ensure!(x.abs() < 20_000.0 && y.abs() < 20_000.0, "a point is far outside the screen");
        let (x, y) = (x.clamp(0.0, v.shown_w as f64), y.clamp(0.0, v.shown_h as f64));
        p.push((v.left as f32 + x as f32 * scale, v.top as f32 + y as f32 * scale));
    }
    let least = if kind == "text" { 1 } else { 2 };
    ensure!(p.len() >= least && p.len() <= 400, "{kind} needs {least} to 400 points");
    let words = crate::risk::clip(s["text"].as_str().unwrap_or(""), 200).to_string();
    let size = s["size"].as_f64().unwrap_or(17.0).clamp(8.0, 120.0) as f32 * scale;
    let mut out = Shape {
        colour: colour(s["colour"].as_str().or(s["color"].as_str()).unwrap_or(""))?,
        thick: s["width"].as_f64().filter(|w| *w <= 60.0).unwrap_or(4.0).clamp(1.0, 60.0) as f32 * scale / 2.0,
        fill: if s["fill"] == true { 1.0 } else { 0.0 },
        ..Default::default()
    };
    let (a, b) = (p[0], p[p.len() - 1]);
    // All four corners of a box are fine too.
    let far = |i: fn(&P) -> f32| p.iter().map(i).fold((f32::MAX, f32::MIN), |m, x| (m.0.min(x), m.1.max(x)));
    let ((l, r), (t, d)) = (far(|q| q.0), far(|q| q.1));
    // Next to a frame: above it, or below if there is no room.
    let above = if t - size * 1.5 > v.top as f32 { t - size * 1.3 } else { d + size * 1.3 };
    let mut at = ((l + r) / 2.0, above);
    match kind {
        "line" => {
            out.lines = vec![p];
            out.fill = 0.0;
        }
        "arrow" => {
            let line = smooth(&p);
            // The head points the way the last bit goes.
            let back = line.iter().rev().find(|q| (q.0 - b.0).hypot(q.1 - b.1) > 6.0 * scale).copied().context("the arrow is too short")?;
            let way = (b.1 - back.1).atan2(b.0 - back.0);
            let long = (out.thick * 5.0).max(11.0 * scale).min(length(&line) * 0.6);
            let wing = |turn: f32| (b.0 - long * (way + turn).cos(), b.1 - long * (way + turn).sin());
            out.lines = vec![line.clone(), vec![wing(0.55), b, wing(-0.55)]];
            out.fill = 0.0;
            let start = line.iter().find(|q| (q.0 - a.0).hypot(q.1 - a.1) > 6.0 * scale).copied().unwrap_or(b);
            let off = (start.1 - a.1).atan2(start.0 - a.0);
            // Behind the start of the arrow, further away if the label is wide.
            let room = size * (0.9 + off.cos().abs() * words.chars().count().min(38) as f32 * 0.3);
            at = (a.0 - off.cos() * room, a.1 - off.sin() * room);
        }
        "circle" => {
            let (x, y, rx, ry) = ((l + r) / 2.0, (t + d) / 2.0, (r - l) / 2.0, (d - t) / 2.0);
            // It starts at the top.
            out.lines = vec![(0..=72).map(|i| (i as f32 / 72.0 * std::f32::consts::TAU).sin_cos()).map(|(s, c)| (x + rx * s, y - ry * c)).collect()];
        }
        "box" => out.lines = vec![vec![(l, t), (r, t), (r, d), (l, d), (l, t)]],
        "highlight" => {
            out.lines = vec![vec![(l, t), (r, t), (r, d), (l, d), (l, t)]];
            (out.fill, out.thick) = (0.35, 0.0);
            if s["colour"].is_null() {
                out.colour = colour("yellow")?;
            }
        }
        "triangle" if p.len() == 2 => out.lines = vec![vec![((l + r) / 2.0, t), (r, d), (l, d), ((l + r) / 2.0, t)]],
        "triangle" => out.lines = vec![p.iter().copied().chain([a]).collect()],
        "path" => out.lines = vec![smooth(&p)],
        "text" => {
            ensure!(!words.is_empty(), "text is missing");
            at = a;
        }
        k => bail!("unknown shape {k:?}"),
    }
    if !words.is_empty() {
        out.label = Some((words, at, size));
        // Keep all of the label on the screen.
        if let Some((t, at, size)) = &mut out.label
            && let Some(l) = letters(t, *at, *size)
        {
            let (w, h) = (l.w as f32 / 2.0 + 2.0, l.h as f32 / 2.0 + 2.0);
            let keep = |p: f32, from: i32, long: i32, half: f32| p.min((from + long) as f32 - half).max(from as f32 + half);
            *at = (keep(at.0, v.left, v.width, w), keep(at.1, v.top, v.height, h));
        }
    }
    Ok(out)
}

/// Draws what the model asked for. Returns how many shapes were added.
pub fn add(args: &Value, v: View) -> Result<usize> {
    let none = vec![];
    let list = args["shapes"].as_array().unwrap_or(&none);
    let wipe = args["clear"] == true;
    ensure!(!list.is_empty() || wipe, "give shapes, or clear");
    ensure!(list.len() <= 60, "give up to 60 shapes at once");
    // All or nothing, so a mistake leaves no half drawing.
    let shapes = list.iter().enumerate().map(|(i, s)| shape(s, v).with_context(|| format!("shape {}", i + 1))).collect::<Result<Vec<_>>>()?;
    if wipe {
        clear();
    }
    let stay = Duration::from_secs_f64(args["seconds"].as_f64().unwrap_or(20.0).clamp(1.0, 600.0));
    let mut all = items();
    ensure!(all.len() + shapes.len() <= 300, "there is too much on the screen. Clear it first");
    let mut born = Instant::now();
    let n = shapes.len();
    // A big drawing appears quicker, so nobody has to wait for it.
    let pace = (8.0 / n.max(1) as f32).min(1.0);
    for shape in shapes {
        let long: f32 = shape.lines.iter().map(|l| length(l)).sum();
        let takes = Duration::from_secs_f32((0.28 + long / 4000.0).min(0.9));
        all.push(Item { shape, born, takes, until: Instant::now() + stay, done: None });
        born += takes.mul_f32(0.55 * pace);
    }
    let last = born + Duration::from_secs(1);
    for i in all.iter_mut().rev().take(n) {
        i.until = i.until.max(last);
    }
    Ok(n)
}

/// The screen with the finished drawing on it, which screenshots leave out.
pub fn picture(v: View) -> Result<Vec<u8>> {
    let r = RECT { left: v.left, top: v.top, right: v.left + v.width, bottom: v.top + v.height };
    screen::hide_from_capture();
    let mut px = screen::grab(r)?;
    let now = Instant::now();
    let shapes: Vec<Shape> = items().iter().filter(|i| i.until > now).map(|i| i.shape.clone()).collect();
    for s in shapes {
        blend(&mut px, (v.left, v.top, v.width, v.height), &paint(&s, 1.0), 1.0);
    }
    Ok(screen::encode(px, v.width, v.height, v)?.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn view() -> View {
        View { left: 100, top: 0, width: 2560, height: 1440, shown_w: 1280, shown_h: 720 }
    }
    fn at(s: &Sprite, x: i32, y: i32) -> [u8; 4] {
        if x < s.left || y < s.top || x >= s.left + s.w || y >= s.top + s.h {
            return [0; 4];
        }
        let i = (((y - s.top) * s.w + x - s.left) * 4) as usize;
        s.px[i..i + 4].try_into().unwrap()
    }

    #[test]
    fn shapes_land_where_the_model_said() {
        let line = paint(&shape(&json!({"shape": "line", "points": [[100, 100], [200, 100]], "colour": "#ff0000", "width": 4}), view()).unwrap(), 1.0);
        assert_eq!(at(&line, 400, 200), [0, 0, 255, 255]);
        assert_eq!(at(&line, 400, 208)[3], 0);
        // Half drawn, the far end is still empty.
        let half = paint(&shape(&json!({"shape": "line", "points": [[100, 100], [200, 100]]}), view()).unwrap(), 0.5);
        assert!(at(&half, 330, 200)[3] == 255 && at(&half, 470, 200)[3] == 0);
        let circle = |fill: bool| paint(&shape(&json!({"shape": "circle", "points": [[100, 100], [200, 200]], "fill": fill}), view()).unwrap(), 1.0);
        assert_eq!((at(&circle(false), 400, 300)[3], at(&circle(true), 400, 300)[3]), (0, 255));
        assert_eq!(at(&circle(false), 400, 200)[3], 255);
        let marked = paint(&shape(&json!({"shape": "highlight", "points": [[100, 100], [200, 200]]}), view()).unwrap(), 1.0);
        assert!((80..100).contains(&at(&marked, 400, 300)[3]));
    }

    #[test]
    fn small_models_are_understood() {
        let place = |s: Value| {
            let l = &shape(&s, view()).unwrap().lines[0];
            let far = |i: fn(&P) -> f32| l.iter().map(i).fold((f32::MAX, f32::MIN), |m, x| (m.0.min(x), m.1.max(x)));
            (far(|q| q.0), far(|q| q.1))
        };
        let same = ((300.0, 500.0), (200.0, 400.0));
        for s in [
            json!({"shape": "square", "points": [[100, 100], [200, 200]]}),
            json!({"shape": "rectangle", "points": "[[100, 100], [200, 200]]"}),
            json!({"shape": "Rect", "points": [{"x": 100, "y": 100}, {"x": 200, "y": 200}]}),
            json!({"shape": "box", "points": [100, 100, 200, 200]}),
            json!({"shape": "box", "points": [[100, 100], [200, 100], [200, 200], [100, 200]]}),
            json!({"shape": "square", "x": 100, "y": 100, "width": 100}),
            json!({"shape": "triangle", "points": [[100, 100], [200, 200]]}),
        ] {
            assert_eq!(place(s.clone()), same, "{s}");
        }
        // Only "a square" is one in the middle.
        assert_eq!(place(json!({"shape": "square"})), ((1180.0, 1580.0), (520.0, 920.0)));
    }

    #[test]
    fn labels_stay_on_the_screen() {
        for p in [[0, 0], [1280, 720]] {
            let s = paint(&shape(&json!({"shape": "text", "points": [p], "text": "Click here first"}), view()).unwrap(), 1.0);
            assert!(s.w > 60 && s.left >= 100 && s.top >= 0 && s.left + s.w <= 2660 && s.top + s.h <= 1440, "{} {} {} {}", s.left, s.top, s.w, s.h);
            assert!(s.px.chunks_exact(4).any(|p| p[1] > 240), "no letters");
        }
    }

    #[test]
    fn mistakes_are_explained() {
        for (s, why) in [
            (json!({"shape": "blob", "points": [[1, 1], [2, 2]]}), "unknown shape"),
            (json!({"shape": "line", "points": [[1, 1]]}), "needs 2"),
            (json!({"shape": "text", "points": [[1, 1]]}), "text is missing"),
            (json!({"shape": "arrow", "points": [[5, 5], [5, 5]]}), "too short"),
            (json!({"shape": "box", "points": [[1, 1], [9, 9]], "colour": "wat"}), "not a colour"),
        ] {
            let e = format!("{:#}", shape(&s, view()).err().unwrap());
            assert!(e.contains(why), "{e}");
        }
    }
}
