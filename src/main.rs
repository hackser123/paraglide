#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod agent;
mod blur;
mod brain;
mod chat;
mod draw;
mod glass;
mod link;
mod motion;
mod pointer;
mod push;
mod quiet;
mod react;
mod risk;
mod screen;
mod shared;
mod shot;
mod sound;
mod tools;
mod ui;
mod voice;
mod whisper;

use eframe::egui;
use shared::{App, Who};
use std::hash::{BuildHasher, Hasher, RandomState};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

fn main() -> anyhow::Result<()> {
    if std::env::args().any(|a| a == "--bridge") {
        return link::bridge();
    }
    // A copy that only shows sample content leaves the real one alone.
    let sample = cfg!(debug_assertions) && std::env::var("PARAGLIDE_SHOW").is_ok_and(|v| v != "1");
    if !sample && !link::only_one() {
        return Ok(());
    }
    if !sample {
        // The app used to be called Freefall. Keep its settings and voice files.
        let home = std::path::PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default());
        for (old, new) in [(".freefall.json", ".paraglide.json"), (".freefall-voice", ".paraglide-voice")] {
            if home.join(old).exists() && !home.join(new).exists() {
                let _ = std::fs::rename(home.join(old), home.join(new));
            }
        }
    }
    screen::dpi_aware();
    let app = App::default();
    app.lock().status = "Ready".into();
    let token: String = (0..4).map(|_| format!("{:016x}", RandomState::new().build_hasher().finish())).collect();
    let port = tools::serve(app.clone(), token.clone())?;
    if !sample {
        link::announce(port, &token);
    }
    pointer::start();
    draw::start();
    watch_user(app.clone());
    if !sample {
        watch_sign_in(app.clone());
        push::watch(app.clone());
    }
    let a = app.clone();
    screen::hotkeys(move |window| {
        let mut s = a.lock();
        if window { s.toggle_window = true } else { s.toggle_voice = true }
        drop(s);
        a.repaint();
    });
    #[cfg(debug_assertions)]
    demo(app.clone());
    let options = eframe::NativeOptions {
        // This renderer supports see-through windows on Windows.
        renderer: eframe::Renderer::Glow,
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([170.0, 120.0])
            .with_decorations(false)
            .with_transparent(true)
            .with_has_shadow(false)
            .with_resizable(false)
            .with_always_on_top()
            .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).unwrap_or_default()),
        ..Default::default()
    };
    eframe::run_native(
        "Paraglide",
        options,
        Box::new(move |cc| {
            // Before the window first shows, so no trace of the frame is left.
            screen::no_frame();
            let _ = app.ctx.set(cc.egui_ctx.clone());
            Ok(Box::new(ui::Panel::new(&cc.egui_ctx, app, port, token)))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

/// PARAGLIDE_SHOW=ask or =caption fills in sample content, to check how it looks. Debug builds only.
#[cfg(debug_assertions)]
fn demo(app: App) {
    match std::env::var("PARAGLIDE_SHOW").as_deref() {
        Ok("caption") => {
            app.log(Who::Claude, "Yes, I can hear you");
            app.lock().busy = true;
            app.status("Working");
        }
        Ok("lookup") => {
            app.lock().busy = true;
            app.looking_up("2026 FIFA World Cup final winner", "fifa.com, bbc.com");
        }
        Ok("draw") => {
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_millis(1700));
                let v = screen::View::new(screen::monitors()[0]);
                let _ = draw::add(&serde_json::json!({"seconds": 5, "shapes": [
                    {"shape": "circle", "points": [[330, 250], [450, 320]], "colour": "red", "text": "This one"},
                    {"shape": "arrow", "points": [[600, 420], [540, 330], [460, 290]], "text": "Click here first"},
                    {"shape": "box", "points": [[700, 260], [900, 340]], "colour": "blue"},
                    {"shape": "highlight", "points": [[710, 290], [890, 312]]},
                    {"shape": "circle", "points": [[760, 420], [880, 540]], "colour": "yellow", "fill": true},
                    {"shape": "circle", "points": [[790, 455], [800, 470]], "colour": "black", "fill": true},
                    {"shape": "circle", "points": [[840, 455], [850, 470]], "colour": "black", "fill": true},
                    {"shape": "path", "points": [[790, 495], [820, 515], [850, 495]], "colour": "black"}
                ]}), v);
            });
        }
        Ok("heard") => app.lock().heard = "Working out what you said...".into(),
        Ok("level") => {
            std::thread::spawn(move || {
                app.lock().listening = true;
                for i in 0.. {
                    app.lock().level = (i % 40) as f32 / 39.0;
                    std::thread::sleep(Duration::from_millis(50));
                }
            });
        }
        // Goes through everything that moves.
        Ok("motion") => {
            std::thread::spawn(move || {
                loop {
                    app.log(Who::Claude, "Yes, I can hear you");
                    std::thread::sleep(Duration::from_millis(1200));
                    app.lock().toggle_voice = false;
                    let a = app.clone();
                    let t = std::thread::spawn(move || a.ask("Click \"Send\" in chrome, \"Inbox - Mail\"", "the control is labelled \"Send\""));
                    std::thread::sleep(Duration::from_millis(1200));
                    app.answer(false);
                    let _ = t.join();
                }
            });
        }
        Ok("ask") => {
            std::thread::spawn(move || app.ask("Click \"Send\" in chrome, \"Inbox - Mail\"", "the control is labelled \"Send\""));
        }
        _ => {}
    }
}

/// Watches for Escape pressed twice, and remembers which app the user was in.
fn watch_user(app: App) {
    std::thread::spawn(move || {
        let mut last: Option<Instant> = None;
        for tick in 0u64.. {
            std::thread::sleep(Duration::from_millis(30));
            if screen::escape_pressed() && !app.injecting.load(Ordering::SeqCst) {
                if last.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) && (app.app_active() || app.lock().busy || draw::showing()) {
                    // With nothing going on, it only takes the drawing away.
                    if app.app_active() || app.lock().busy { app.halt() } else { draw::clear() }
                    last = None;
                } else {
                    last = Some(Instant::now());
                }
            }
            let w = screen::foreground();
            if screen::mouse_clicked() && !app.injecting.load(Ordering::SeqCst) && !screen::is_ours(screen::window_at(screen::cursor())) {
                app.user_clicked.store(true, Ordering::SeqCst);
            }
            if !w.is_invalid() && !screen::is_ours(w) {
                app.last_window.store(w.0 as isize, Ordering::SeqCst);
            }
            if tick % 10 == 0 {
                screen::hide_from_capture();
                screen::no_frame();
            }
        }
    });
}

/// Checks whether the picked model can be used, and keeps checking until it can.
fn watch_sign_in(app: App) {
    std::thread::spawn(move || {
        let (mut checked, mut wait) = (None, 0);
        loop {
            let (brain, via_app, need) = {
                let s = app.lock();
                (s.brain, s.via_app, s.need_login)
            };
            let new = checked != Some((brain, via_app));
            if via_app {
                checked = Some((brain, via_app));
                app.lock().need_login = false;
            } else if new || (need && wait == 0) {
                let access = brain::access(brain);
                let mut s = app.lock();
                // The user may have picked another one meanwhile.
                if s.brain == brain && !s.via_app {
                    checked = Some((brain, via_app));
                    s.need_login = access != brain::Access::Ready;
                    s.missing = access == brain::Access::NotInstalled;
                    let connected = need && !new && !s.need_login;
                    drop(s);
                    if connected {
                        app.log(Who::Claude, "Connected. What should I do?");
                        ui::find_models(&app);
                    }
                }
                wait = 8;
                app.repaint();
            }
            wait = i32::max(wait - 1, 0);
            std::thread::sleep(Duration::from_millis(500));
        }
    });
}
