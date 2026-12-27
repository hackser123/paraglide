//! The floating blob, its status pill, the caption bubbles and the text box.

use crate::agent::Agent;
use crate::brain::{self, Brain};
use crate::shared::{App, Who};
use crate::motion::{self, Swap};
use crate::voice::{self, Heard};
use crate::glass::{Glass, Light};
use crate::{blur, pointer, push, risk::clip, screen, sound};
use eframe::egui::{self, Align, Color32, CornerRadius, FontId, Frame, Layout, Margin, Pos2, RichText, Sense, Stroke, Vec2, pos2, vec2};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

const CORAL: Color32 = Color32::from_rgb(217, 119, 87);
const WHITE: Color32 = Color32::from_rgb(252, 252, 252);
const INK: Color32 = Color32::from_rgb(38, 36, 34);
const SOFT: Color32 = Color32::from_gray(195);
const WIDE: f32 = 290.0;
const NARROW: f32 = 130.0;
/// Room for the slider and the row below it, while the text box is closed.
const ROOMY: f32 = 214.0;

/// Effort levels: what Claude calls them, and what the slider shows.
const EFFORT: [(&str, &str); 5] = [("low", "Low"), ("medium", "Medium"), ("high", "High"), ("xhigh", "Extra high"), ("max", "Max")];
/// How long to hold the icon before it turns into the slider, in seconds.
const HOLD: f64 = 0.28;

struct Settings {
    text: [u8; 3],
    back: [u8; 3],
    speed: String,
    aloud: bool,
    /// Which of `EFFORT` is picked. None until the user picks one.
    effort: Option<usize>,
    /// For Claude and ChatGPT: messages go to the chat in their app, not to one that Paraglide runs.
    in_app: [bool; 2],
}

/// The colour that goes with each model.
fn accent(brain: Brain) -> Color32 {
    match brain {
        Brain::Claude => CORAL,
        Brain::ChatGpt => Color32::from_rgb(16, 163, 127),
        Brain::Ollama => Color32::from_rgb(205, 205, 212),
    }
}

/// What can be picked in the row below the slider.
#[derive(Clone, Copy, PartialEq)]
enum Pick {
    Model(Brain),
    Speed,
}

impl Pick {
    const ALL: [Pick; 4] = [Pick::Model(Brain::Claude), Pick::Model(Brain::ChatGpt), Pick::Model(Brain::Ollama), Pick::Speed];

    fn name(self) -> &'static str {
        match self {
            Pick::Model(b) => b.name(),
            Pick::Speed => "Speed mode",
        }
    }
}

/// Looks up which models there are to pick from.
pub fn find_models(app: &App) {
    let (app, brain) = (app.clone(), app.lock().brain);
    if cfg!(test) {
        return;
    }
    std::thread::spawn(move || {
        let all = brain::models(brain).unwrap_or_default();
        let mut s = app.lock();
        if s.brain == brain {
            s.models = all;
        }
        drop(s);
        app.repaint();
    });
}

fn settings_path() -> PathBuf {
    PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()).join(".paraglide.json")
}

/// What the bubble under the icon shows.
#[derive(Clone, PartialEq)]
enum Bubble {
    Ask(String, String),
    Heard(String),
    /// What is looked up on the web, and the sites found.
    Look(String, String),
    Say(Who, String),
}

pub struct Panel {
    app: App,
    agent: Agent,
    tx: Sender<String>,
    rx: Receiver<String>,
    set: Settings,
    open: bool,
    settings: bool,
    /// The sound screen, while it is open.
    sound: Option<std::sync::Arc<std::sync::Mutex<sound::Devices>>>,
    visible: bool,
    /// The window is really there. It stays a moment longer than `visible`, to fade out.
    shown: bool,
    /// How far the panel has faded in, from 0 to 1.
    seen: f32,
    quitting: bool,
    focus: bool,
    dragging: bool,
    /// The mouse is on the icon, so the window makes room for the slider before it is needed.
    near: bool,
    /// The mic is on because the push to talk keys are down.
    pushed: bool,
    /// The last message was spoken with them, so the reply is read aloud too.
    spoke: bool,
    /// The push to talk keys that are saved.
    keys: Vec<u16>,
    /// The icon is held down and shows as the effort slider.
    sliding: bool,
    /// The pointer has moved since then, so it decides the level.
    steering: bool,
    /// The effort before the slider was used, for when a model is picked instead.
    kept: Option<usize>,
    /// What is under the pointer in the row below the slider.
    aim: Option<Pick>,
    mark: Swap<Brain>,
    /// ChatGPT's logo.
    logo: egui::TextureHandle,
    /// How far the icon has turned into the slider, from 0 to 1.
    morph: f32,
    /// 0 is the top left corner, 1 the top middle, 2 the top right.
    spot: usize,
    size: Vec2,
    /// The size the contents need, and since when.
    needs: (Vec2, f64),
    /// How far the window still is from its place.
    slide: Vec2,
    /// Where the icon is in its turn and its beat.
    turn: f32,
    beat: f32,
    bubble: Swap<Bubble>,
    word: Swap<String>,
    page: Swap<bool>,
    /// What the sound screen shows while it fades out.
    devices: sound::Devices,
    glass: Option<egui::TextureHandle>,
    /// The area the glass picture covers, in points.
    covers: Vec2,
    light: std::sync::Arc<Light>,
    placed: Option<(Pos2, Vec2)>,
    /// How much of the log has been read aloud.
    spoken: usize,
}

impl Panel {
    pub fn new(ctx: &egui::Context, app: App, port: u16, token: String) -> Self {
        ctx.set_theme(egui::Theme::Dark);
        ctx.all_styles_mut(|s| {
            for (style, font) in s.text_styles.iter_mut() {
                font.size = if *style == egui::TextStyle::Small { 9.5 } else { 11.5 };
            }
            s.visuals.override_text_color = Some(WHITE);
            s.spacing.button_padding = vec2(7.0, 2.0);
            s.spacing.item_spacing = vec2(5.0, 4.0);
            for w in [&mut s.visuals.widgets.inactive, &mut s.visuals.widgets.hovered, &mut s.visuals.widgets.active] {
                w.corner_radius = CornerRadius::same(12);
            }
            // Clear buttons, so they belong to the glass.
            for (w, a) in [(&mut s.visuals.widgets.inactive, 38), (&mut s.visuals.widgets.hovered, 64), (&mut s.visuals.widgets.active, 84)] {
                w.bg_fill = Color32::from_white_alpha(a);
                w.weak_bg_fill = Color32::from_white_alpha(a);
            }
            s.visuals.selection.bg_fill = CORAL;
            s.animation_time = 0.16;
        });
        let saved: Value = std::fs::read(settings_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let color = |k: &str, d: [u8; 3]| serde_json::from_value(saved[k].clone()).unwrap_or(d);
        let set = Settings {
            text: color("text", [255, 255, 255]),
            back: color("back", [0, 0, 0]),
            speed: saved["speed"].as_str().unwrap_or("Balanced").into(),
            aloud: saved["aloud"].as_bool().unwrap_or(true),
            effort: saved["effort"].as_str().and_then(|e| EFFORT.iter().position(|(n, _)| *n == e)),
            in_app: [saved["via_app"].as_bool().unwrap_or(true), saved["chatgpt_app"].as_bool().unwrap_or(false)],
        };
        let mut agent = Agent::new(app.clone(), port, token);
        for (m, k) in agent.models.iter_mut().zip(["model", "chatgpt_model", "ollama_model"]) {
            if let Some(v) = saved[k].as_str() {
                *m = v.into();
            }
        }
        agent.brain = saved["brain"].as_str().and_then(Brain::from_name).unwrap_or_default();
        agent.effort = EFFORT[set.effort.unwrap_or(0)].0;
        agent.quick = saved["speed_mode"].as_bool().unwrap_or(false);
        #[cfg(debug_assertions)]
        if let Some(b) = std::env::var("PARAGLIDE_BRAIN").ok().and_then(|n| Brain::from_name(&n)) {
            agent.brain = b;
        }
        let talk_keys: Vec<u16> = match saved["talk_keys"].as_array() {
            Some(a) => a.iter().filter_map(|k| k.as_u64()).filter(|k| *k < 0xFF).map(|k| k as u16).collect(),
            None => vec![push::DEFAULT],
        };
        {
            let mut s = app.lock();
            s.ask_everything = saved["ask_everything"].as_bool().unwrap_or(false);
            s.always_welcome = saved["always_allow"].as_bool().unwrap_or(false);
            s.no_stops = !saved["stop_if_risky"].as_bool().unwrap_or(true);
            crate::shot::share(saved["in_shares"].as_bool().unwrap_or(true) && !cfg!(test));
            s.alongside = saved["alongside"].as_bool().unwrap_or(false);
            s.auto_send = saved["send_spoken"].as_bool().unwrap_or(true);
            s.talk_keys = talk_keys.clone();
            s.brain = agent.brain;
            s.via_app = set.in_app.get(agent.brain as usize).copied().unwrap_or(false);
            s.quick = agent.quick;
            s.new_effort = if agent.quick { Some("low") } else { set.effort.map(|e| EFFORT[e].0) };
        }
        find_models(&app);
        *sound::SPEAKER.lock().unwrap() = saved["speaker"].as_str().map(String::from);
        screen::no_frame();
        let (tx, rx) = channel();
        let p = Panel {
            app,
            agent,
            tx,
            rx,
            set,
            open: true,
            settings: cfg!(debug_assertions) && std::env::var("PARAGLIDE_SHOW").is_ok_and(|v| v == "menu" || v == "sound"),
            sound: None,
            visible: true,
            shown: true,
            seen: 0.0,
            quitting: false,
            focus: true,
            dragging: false,
            spot: 1,
            near: false,
            pushed: false,
            spoke: false,
            keys: talk_keys,
            size: vec2(NARROW, 90.0),
            needs: (Vec2::ZERO, 0.0),
            slide: Vec2::ZERO,
            turn: 0.0,
            beat: 0.0,
            bubble: Swap::default(),
            word: Swap::default(),
            page: Swap::default(),
            devices: Default::default(),
            glass: None,
            covers: vec2(1.0, 1.0),
            light: Default::default(),
            sliding: false,
            steering: false,
            kept: None,
            aim: None,
            mark: Swap::default(),
            logo: {
                let dots = include_bytes!("chatgpt.alpha").iter().map(|a| Color32::from_white_alpha(*a)).collect();
                ctx.load_texture("logo", egui::ColorImage::new([128, 128], dots), egui::TextureOptions { mipmap_mode: Some(egui::TextureFilter::Linear), ..egui::TextureOptions::LINEAR })
            },
            morph: 0.0,
            placed: None,
            spoken: 0,
        };
        p.apply_speed();
        p
    }

    fn apply_speed(&self) {
        let ms = match self.set.speed.as_str() {
            "Deliberate" => 600,
            "Fast" => 60,
            _ => 180,
        };
        pointer::TRAVEL.store(ms, Ordering::Relaxed);
    }

    fn save(&self) {
        if cfg!(test) {
            return; // tests must not touch the user's settings
        }
        let s = self.app.lock();
        // A chat in the app can also have started listening by itself.
        let mut in_app = self.set.in_app;
        if let Some(a) = in_app.get_mut(self.agent.brain as usize) {
            *a = s.via_app;
        }
        let v = json!({
            "text": self.set.text, "back": self.set.back, "speed": self.set.speed, "aloud": self.set.aloud,
            "model": self.agent.models[0], "chatgpt_model": self.agent.models[1], "ollama_model": self.agent.models[2], "brain": self.agent.brain.name(), "ask_everything": s.ask_everything, "stop_if_risky": !s.no_stops, "always_allow": s.always_welcome, "send_spoken": s.auto_send, "via_app": in_app[0], "chatgpt_app": in_app[1],
            "speaker": *sound::SPEAKER.lock().unwrap(),
            "effort": self.set.effort.map(|e| EFFORT[e].0), "speed_mode": self.agent.quick, "talk_keys": s.talk_keys, "alongside": s.alongside, "in_shares": crate::shot::shared()
        });
        let _ = std::fs::write(settings_path(), v.to_string());
    }

    fn mic(&mut self, on: bool) {
        if on && cfg!(test) {
            self.app.lock().listening = true; // tests leave the microphone alone
        } else if on {
            voice::on(self.app.clone(), self.tx.clone(), self.pushed);
        } else {
            voice::off(&self.app);
            voice::hush();
        }
    }

    fn stop(&mut self) {
        voice::hush();
        self.agent.stop();
    }

    /// The X: drops what was said, before it is sent.
    fn forget(&mut self) {
        let (known, listening) = (crate::whisper::unfinished(), self.app.lock().listening);
        crate::whisper::cancel(&self.app);
        if !known && listening {
            // Windows dictation can only be cancelled by starting again.
            self.mic(false);
            self.mic(true);
        }
    }

    fn hear(&mut self) {
        while let Ok(t) = self.rx.try_recv() {
            let (question, auto) = {
                let mut s = self.app.lock();
                s.heard.clear();
                (s.pending.is_some(), s.auto_send && !s.unsure)
            };
            let heard = voice::understand(&t, question);
            if voice::SPEAKING.load(Ordering::SeqCst) && heard != Some(Heard::Stop) {
                continue;
            }
            match heard {
                Some(Heard::Yes) => self.app.answer(true),
                Some(Heard::No) => self.app.answer(false),
                Some(Heard::Stop) => self.stop(),
                Some(Heard::Say(t)) if auto && !question => self.deliver(&t),
                Some(Heard::Say(t)) => {
                    self.open = true;
                    let mut s = self.app.lock();
                    if !s.draft.is_empty() {
                        s.draft.push(' ');
                    }
                    s.draft.push_str(&t);
                }
                None => {}
            }
        }
    }

    fn read_aloud(&mut self) {
        let (say, len) = {
            let s = self.app.lock();
            let new = s.log.iter().skip(self.spoken).filter(|(w, _)| *w == Who::Claude).map(|(_, t)| t.as_str());
            (new.collect::<Vec<_>>().join(" "), s.log.len())
        };
        self.spoken = len;
        if !say.is_empty() && self.set.aloud && (self.spoke || self.app.lock().listening) {
            voice::speak(say);
        }
    }

    /// Sends a message to the chat in the Claude app, or to the model Paraglide runs.
    fn deliver(&mut self, text: &str) {
        if !self.app.lock().via_app {
            self.agent.send(text);
            return;
        }
        voice::hush();
        self.app.log(Who::You, text);
        crate::chat::deliver(&self.app, text);
    }

    /// Changes who gets the messages. `app`: the chat in its app, or one that Paraglide runs.
    fn choose(&mut self, brain: Brain, app: bool) {
        self.agent.stop();
        self.agent.brain = brain;
        if let Some(a) = self.set.in_app.get_mut(brain as usize) {
            *a = app;
        }
        {
            let mut s = self.app.lock();
            s.via_app = app && brain != Brain::Ollama;
            if s.brain != brain {
                s.models.clear();
            }
            s.brain = brain;
            s.need_login = false;
            s.missing = false;
            s.caption = None;
            s.inbox.clear();
            s.listener = None;
            s.linked = None;
            s.status = "Ready".into();
        }
        find_models(&self.app);
        self.save();
    }

    fn submit(&mut self) {
        let t = std::mem::take(&mut self.app.lock().draft);
        if !t.trim().is_empty() {
            self.spoke = false;
            self.deliver(t.trim());
        }
    }

    fn refresh_glass(&mut self, ctx: &egui::Context) {
        let scale = ctx.pixels_per_point();
        let area = ctx.input(|i| i.viewport().outer_rect).filter(|_| self.shown).map(|r| windows::Win32::Foundation::RECT {
            left: (r.left() * scale).round() as i32,
            top: (r.top() * scale).round() as i32,
            right: (r.right() * scale).round() as i32,
            bottom: (r.bottom() * scale).round() as i32,
        });
        let app = self.app.clone();
        blur::watch(area, move || app.repaint());
        if let Some(g) = blur::latest() {
            self.covers = vec2(g.covers.0, g.covers.1) / scale;
            let level = g.rgb.chunks_exact(3).map(|p| ((p[0] as u32 * 54 + p[1] as u32 * 183 + p[2] as u32 * 19) >> 8) as u8).collect();
            self.light = std::sync::Arc::new(Light { width: g.width, height: g.height, level });
            let image = egui::ColorImage::from_rgb([g.width, g.height], &g.rgb);
            match &mut self.glass {
                Some(t) => t.set(image, egui::TextureOptions::LINEAR),
                None => self.glass = Some(ctx.load_texture("glass", image, egui::TextureOptions::LINEAR)),
            }
        }
    }

    /// The monitor the panel is on, in points.
    fn monitor(&self, ctx: &egui::Context) -> egui::Rect {
        let scale = ctx.pixels_per_point();
        let all: Vec<egui::Rect> = screen::monitors()
            .iter()
            .map(|r| egui::Rect::from_min_max(pos2(r.left as f32, r.top as f32) / scale, pos2(r.right as f32, r.bottom as f32) / scale))
            .collect();
        let here = ctx.input(|i| i.viewport().outer_rect).map(|r| r.center());
        let on = here.and_then(|c| all.iter().find(|m| m.contains(c)));
        *on.or(all.first()).unwrap_or(&egui::Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0)))
    }

    fn corner(&self, m: egui::Rect, spot: usize) -> Pos2 {
        // The icon keeps its place when the window makes room for the slider.
        let spare = (ROOMY - self.size.x).max(0.0) / 2.0;
        let x = match spot {
            0 => m.left() + 12.0 + spare,
            1 => m.center().x - self.size.x / 2.0,
            _ => m.right() - self.size.x - 12.0 - spare,
        };
        pos2(x.round(), m.top() + 10.0)
    }

    /// Keeps the window as small as what it shows, so it does not block the apps below.
    fn place(&mut self, ctx: &egui::Context) {
        let m = self.monitor(ctx);
        if self.dragging {
            if ctx.input(|i| i.pointer.primary_down()) {
                return;
            }
            self.dragging = false;
            if let Some(r) = ctx.input(|i| i.viewport().outer_rect) {
                let t = (r.center().x - m.left()) / m.width();
                self.spot = if t < 0.33 { 0 } else if t < 0.67 { 1 } else { 2 };
            }
            // It slides from where it was let go.
            self.placed = ctx.input(|i| i.viewport().outer_rect).map(|r| (r.min, r.size()));
        }
        if let Some((x, y)) = self.app.lock().move_away.take() {
            let p = pos2(x as f32, y as f32) / ctx.pixels_per_point();
            let covers = |s: usize| egui::Rect::from_min_size(self.corner(m, s), self.size).expand(8.0).contains(p);
            // Already on its way if its own place is free.
            let free = (0..3).map(|n| (self.spot + n) % 3).find(|&s| !covers(s));
            self.spot = free.unwrap_or(self.spot);
        }
        // Slide there from where it is now, measured from the middle, where the icon is.
        let home = self.corner(m, self.spot);
        let middle = |p: Pos2, s: Vec2| pos2(p.x + s.x / 2.0, p.y);
        if let Some((p, size)) = self.placed {
            self.slide = middle(p, size) - middle(home, self.size);
        }
        self.slide *= (-motion::dt(ctx) * 11.0).exp();
        if self.slide.length() < 0.6 {
            self.slide = Vec2::ZERO;
        } else {
            ctx.request_repaint();
        }
        let want = (home + self.slide, self.size);
        if self.placed != Some(want) {
            if self.placed.is_none_or(|p| p.1 != want.1) {
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(want.1));
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(want.0.round()));
            self.placed = Some(want);
        }
    }

    /// The window grows at once with some room to spare, and shrinks when everything is still.
    fn fit(&mut self, ctx: &egui::Context, needs: Vec2) {
        let now = ctx.input(|i| i.time);
        if (self.needs.0 - needs).abs().max_elem() > 0.5 {
            self.needs = (needs, now);
        }
        if needs.x > self.size.x || needs.y > self.size.y {
            self.size = vec2(self.size.x.max(needs.x), if needs.y > self.size.y { needs.y + 90.0 } else { self.size.y });
        } else if now - self.needs.1 > 0.2 {
            self.size = needs;
        }
    }

    /// Changes the effort level, for the next message.
    fn set_effort(&mut self, level: usize) {
        self.set.effort = Some(level);
        let name = EFFORT[level].0;
        {
            let mut s = self.app.lock();
            s.new_effort = Some(name);
            s.quick = false;
        }
        // Picking a level is a choice against speed mode.
        let was_quick = std::mem::take(&mut self.agent.quick);
        if self.agent.effort != name || was_quick {
            self.agent.effort = name;
            if !self.app.lock().via_app {
                self.agent.restart();
            }
        }
        self.save();
    }

    /// Switches speed mode on or off, for the next message.
    fn set_quick(&mut self, on: bool) {
        self.agent.quick = on;
        {
            let mut s = self.app.lock();
            s.quick = on;
            s.new_effort = Some(if on { "low" } else { self.agent.effort });
        }
        if !self.app.lock().via_app {
            self.agent.restart();
        }
        self.save();
    }

    /// The icon. Click opens the text box, drag moves it, and holding it stretches it into the effort slider.
    fn blob(&mut self, ui: &mut egui::Ui, busy: bool, listening: bool, glass: &Glass) {
        let ctx = ui.ctx().clone();
        // Room to grow while listening.
        let tall = motion::glide(&ctx, ui.scope_id().with("tall"), if listening { 76.0 } else { 50.0 });
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), tall), Sense::hover());
        let row = egui::Rect::from_center_size(row.center(), vec2(row.width(), 50.0));
        let r = ui.interact(egui::Rect::from_center_size(row.center(), vec2(50.0, 50.0)), ui.scope_id().with("blob"), Sense::click_and_drag());
        let (center, t) = (row.center(), ui.input(|i| i.time) as f32);

        self.near = r.hovered() || r.is_pointer_button_down_on();

        // Hold still for a moment to start sliding.
        let (down, pressed_at, from, at) = ui.input(|i| {
            let p = &i.pointer;
            (p.primary_down(), p.press_start_time(), p.press_origin(), p.latest_pos())
        });
        let held = r.is_pointer_button_down_on() && down && !self.dragging;
        let moved = from.zip(at).map_or(0.0, |(a, b)| a.distance(b));
        let was_sliding = self.sliding;
        if held && !self.sliding {
            let left = pressed_at.map_or(HOLD, |s| HOLD - (ui.input(|i| i.time) - s));
            if moved < 5.0 && left <= 0.0 {
                self.sliding = true;
                self.steering = false;
                self.kept = self.set.effort;
            } else if left > 0.0 {
                ctx.request_repaint_after(Duration::from_secs_f64(left));
            }
        }
        let demo = cfg!(debug_assertions) && std::env::var("PARAGLIDE_SHOW").is_ok_and(|v| v == "effort");
        if demo {
            // As it usually is: with the text box closed and nothing else to make the window wide.
            self.open = false;
            self.app.lock().need_login = false;
            self.sliding = t % 3.0 > 1.5;
            self.set.effort = Some(if t % 3.0 > 2.2 { 3 } else { 1 });
            self.agent.brain = Brain::ALL[(t / 3.0) as usize % 3];
            self.agent.quick = (t / 3.0) as usize % 2 == 1;
        }

        // The window already made room for the slider, so nothing jumps.
        let track = (row.width() - 40.0).min(170.0);
        let left = center.x - track / 2.0;
        let stop = |level: usize| left + track * level as f32 / (EFFORT.len() - 1) as f32;
        // In speed mode the slider rests at its quickest end.
        let quick = self.agent.quick;
        let rest = |e: Option<usize>| if quick { 0 } else { e.unwrap_or(0) };
        let mut level = rest(self.set.effort);
        let mut goal = stop(level);
        let place = |i: usize| center.x + GAP * (i as f32 - 1.5);
        if self.sliding && !demo {
            self.steering |= moved > 5.0;
            // Below the slider, the pointer picks a model instead.
            let below = at.filter(|p| p.y > center.y + 25.0);
            self.aim = below.and_then(|p| (0..4).find(|i| (p.x - place(*i)).abs() < GAP / 2.0)).map(|i| Pick::ALL[i]);
            if below.is_some() {
                self.set.effort = self.kept;
                level = rest(self.kept);
                goal = stop(level);
            } else if let Some(p) = at.filter(|_| self.steering) {
                goal = p.x.clamp(left, left + track);
                level = ((goal - left) / track * (EFFORT.len() - 1) as f32).round() as usize;
            }
            if !down {
                if let Some(a) = self.aim.take() {
                    match a {
                        Pick::Model(b) if b != self.agent.brain => self.choose(b, self.set.in_app.get(b as usize).copied().unwrap_or(false)),
                        Pick::Model(_) => {}
                        Pick::Speed => self.set_quick(!quick),
                    }
                } else if self.steering && below.is_none() {
                    self.set_effort(level);
                }
                self.sliding = false;
                goal = stop(level);
            } else if self.steering && below.is_none() {
                self.set.effort = Some(level);
            }
        }
        let ease = egui::emath::easing::cubic_in_out;
        let m = ctx.animate_bool_with_time_and_easing(ui.scope_id().with("morph"), self.sliding, 0.32, ease);
        let knob_x = ctx.animate_value_with_time(ui.scope_id().with("knob"), goal, 0.12);
        self.morph = m;
        // The icon itself becomes the knob.
        let c = pos2(egui::lerp(center.x..=knob_x, m), center.y);

        let color = motion::tint(&ctx, ui.scope_id().with("accent"), accent(self.agent.brain));
        if m > 0.0 {
            // The models and speed mode, below the slider.
            let (r, _) = ui.allocate_exact_size(vec2(row.width(), 38.0 * m), Sense::hover());
            let spot = ui.painter().add(egui::Shape::Noop);
            let back = egui::Rect::from_center_size(r.center(), vec2(GAP * 4.0 + 2.0, 34.0) * m);
            glass.faded(ui.painter(), spot, back, (17.0 * m) as u8, DARK, m);
            for (i, b) in Pick::ALL.into_iter().enumerate() {
                let hot = motion::fade(&ctx, ui.scope_id().with(b.name()), self.aim == Some(b));
                let on = if let Pick::Model(b) = b { b == self.agent.brain } else { self.agent.quick };
                let here = motion::fade(&ctx, ui.scope_id().with((b.name(), "here")), on);
                let at = pos2(egui::lerp(center.x..=place(i), m), r.center().y);
                let mut p = ui.painter().clone();
                p.multiply_opacity(m);
                p.circle_filled(at, 14.5, Color32::from_white_alpha((26.0 * here + 40.0 * hot) as u8));
                p.multiply_opacity(egui::lerp(0.6..=1.0, here.max(hot)));
                let k = (0.46 + 0.09 * hot) * m;
                match b {
                    Pick::Model(b) => mark(&p, b, self.logo.id(), at, k, 0.3 + hot, 0.0),
                    Pick::Speed => bolt(&p, at, 1.75 * k, motion::tint(&ctx, ui.scope_id().with("bolt"), if on { GOLD } else { WHITE })),
                }
            }
            let x = center.x;
            ui.painter().line_segment([pos2(x + GAP * m, r.center().y - 9.0 * m), pos2(x + GAP * m, r.center().y + 9.0 * m)], Stroke::new(1.0, Color32::from_white_alpha((50.0 * m) as u8)));

            let bar = egui::Rect::from_center_size(center, vec2(egui::lerp(30.0..=track + 34.0, m), egui::lerp(34.0..=28.0, m)));
            let spot = ui.painter().add(egui::Shape::Noop);
            glass.faded(ui.painter(), spot, bar, 14, DARK, m);
            let p = ui.painter();
            let line = |a: f32, b: f32, color: Color32| {
                p.rect_filled(egui::Rect::from_min_max(pos2(a, center.y - 2.5), pos2(b.max(a), center.y + 2.5)), 2.5, color);
            };
            let (a, b) = (egui::lerp(center.x..=left, m), egui::lerp(center.x..=left + track, m));
            line(a, b, Color32::from_white_alpha((45.0 * m) as u8));
            line(a, c.x, color.gamma_multiply(m));
            for i in 0..EFFORT.len() {
                p.circle_filled(pos2(egui::lerp(center.x..=stop(i), m), center.y), 1.6, Color32::from_white_alpha((150.0 * m) as u8));
            }
        }

        let p = ui.painter();
        // Breathes while idle, bounces while listening, spins while working.
        let (turn, pace, reach) = if busy { (1.6, 5.0, 1.2) } else if listening { (0.4, 2.5, 0.8) } else { (0.15, 1.5, 0.6) };
        let calm = |name: &str, v: f32| motion::drift(&ctx, ui.scope_id().with(name), v);
        self.turn += calm("turn", turn) * motion::dt(&ctx);
        self.beat += calm("pace", pace) * motion::dt(&ctx);
        let (spin, beat) = (self.turn, self.beat.sin() * calm("reach", reach));
        let lift = calm("lift", if held { 0.92 } else if r.hovered() { 1.07 } else { 1.0 });
        // It rolls along the track.
        let spin = spin + (c.x - center.x) / 14.0;
        // It swells with the sound of the user's voice.
        let level = if listening { self.app.lock().level } else { 0.0 };
        let level = ctx.animate_value_with_time(ui.scope_id().with("level"), level, 0.09) * (1.0 - m);
        let k = egui::lerp(1.0..=0.56, m) * (1.0 + 0.5 * level) * lift;
        if level > 0.02 {
            p.circle_filled(c, 23.0 + 14.0 * level, color.gamma_multiply(0.22 * level.sqrt()));
        }
        // A new model's icon spins in as the old one shrinks away.
        let (shown, seen) = self.mark.step(&ctx, Some(self.agent.brain), |a, b| a == b);
        let mut p = p.clone();
        p.multiply_opacity(seen);
        mark(&p, shown.unwrap_or_default(), self.logo.id(), c, k * (0.4 + 0.6 * seen), spin + 2.5 * (1.0 - seen), beat);

        // A small bolt on the icon shows that speed mode is on.
        let on = motion::fade(&ctx, ui.scope_id().with("quick"), self.agent.quick) * (1.0 - m);
        if on > 0.0 {
            let at = c + vec2(15.0, 15.0);
            let mut p = ui.painter().clone();
            p.multiply_opacity(on);
            p.circle_filled(at, 8.0 * on, DARK);
            bolt(&p, at, 0.62 * on, GOLD);
        }

        if self.sliding || was_sliding {
            return; // letting go of the slider is not a click
        }
        if r.drag_started() {
            self.dragging = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        if r.on_hover_text("Click to type. Hold for effort, models and speed mode. Drag to a corner.").clicked() {
            self.open = !self.open;
            self.focus = self.open;
            self.settings = false;
        }
    }

    fn open_sound(&mut self) {
        let app = self.app.clone();
        self.sound = Some(sound::watch(move || app.repaint()));
    }

    /// Picks the microphone and the speaker.
    fn sound_ui(&mut self, ui: &mut egui::Ui, now: sound::Devices) {
        ui.horizontal(|ui| {
            if motion::button(ui, "Back", false, false).clicked() {
                self.sound = None;
            }
            ui.label(RichText::new("Sound").strong().size(12.5));
        });
        let row = |ui: &mut egui::Ui, on: bool, name: &str| {
            motion::button(ui, name, on, true).clicked() && !on
        };
        egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
            ui.label(RichText::new("Microphone (changes it in Windows too)").small().color(SOFT));
            for m in &now.mics {
                if row(ui, m.id == now.mic, &m.name) {
                    match sound::pick_mic(&m.id) {
                        Ok(()) if self.app.lock().listening => self.mic(true),
                        Ok(()) => {}
                        Err(e) => self.app.log(Who::Note, format!("Could not change the microphone: {e:#}")),
                    }
                }
            }
            if now.mics.is_empty() {
                ui.label(if now.ready { "No microphone found" } else { "Looking for microphones..." });
            }
            // Speech is quiet on this scale, so show it bigger.
            let level = ui.ctx().animate_value_with_time(ui.scope_id().with("level"), now.level.sqrt().min(1.0), 0.08);
            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 10.0), Sense::hover());
            let bar = egui::Rect::from_center_size(r.center(), vec2(r.width(), 4.0));
            ui.painter().rect_filled(bar, 2.0, Color32::from_white_alpha(45));
            ui.painter().rect_filled(egui::Rect::from_min_size(bar.min, vec2(bar.width() * level, 4.0)), 2.0, CORAL);

            ui.label(RichText::new("Paraglide's voice").small().color(SOFT));
            let picked = sound::SPEAKER.lock().unwrap().clone();
            let missing = picked.as_ref().is_some_and(|p| !now.speakers.is_empty() && !now.speakers.iter().any(|s| s.id == *p));
            let mut choice = None;
            if row(ui, picked.is_none() || missing, "Same as Windows") {
                choice = Some(None);
            }
            for s in &now.speakers {
                if row(ui, picked.as_ref() == Some(&s.id), &s.name) {
                    choice = Some(Some(s.id.clone()));
                }
            }
            if let Some(c) = choice {
                *sound::SPEAKER.lock().unwrap() = c;
                self.save();
                voice::speak("This is how I sound here.".into());
            }
        });
    }

    fn settings_ui(&mut self, ui: &mut egui::Ui) {
        if self.sound.is_none() && cfg!(debug_assertions) && std::env::var("PARAGLIDE_SHOW").is_ok_and(|v| v == "sound") {
            self.open_sound();
        }
        if let Some(s) = &self.sound {
            self.devices = s.lock().unwrap().clone();
        }
        // While the settings close, the page stays as it is.
        let (page, seen) = if self.settings { self.page.step(ui.ctx(), Some(self.sound.is_some()), |a, b| a == b) } else { self.page.now() };
        ui.multiply_opacity(seen);
        if page == Some(true) {
            let now = self.devices.clone();
            self.sound_ui(ui, now);
            return;
        }
        let via = self.app.lock().via_app;
        let brain = self.agent.brain;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.label("Talk to");
            for (b, tip) in [
                (Brain::Claude, "Uses your Claude plan"),
                (Brain::ChatGpt, "Uses your ChatGPT plan"),
                (Brain::Ollama, "Uses a model that Ollama runs on this computer"),
            ] {
                if motion::button(ui, b.name(), brain == b, false).on_hover_text(tip).clicked() && brain != b {
                    self.choose(b, self.set.in_app.get(b as usize).copied().unwrap_or(false));
                }
            }
        });
        if brain != Brain::Ollama {
            ui.horizontal(|ui| {
                ui.label("Through");
                let name = brain.name();
                for (text, app, tip) in [
                    (format!("{name} app"), true, format!("Uses the chat that is open in the {name} app. No extra sign-in.")),
                    ("Own sign-in".into(), false, format!("Paraglide runs {name} itself. Connect once.")),
                ] {
                    if motion::button(ui, text, via == app, false).on_hover_text(tip).clicked() && via != app {
                        self.choose(brain, app);
                    }
                }
            });
        }
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("speed").width(84.0).selected_text(&self.set.speed).show_ui(ui, |ui| {
                for s in ["Deliberate", "Balanced", "Fast"] {
                    ui.selectable_value(&mut self.set.speed, s.into(), s);
                }
            });
            self.apply_speed();
            // In the Claude app, the model is picked there.
            if !via {
                let all = self.app.lock().models.clone();
                let picked = &mut self.agent.models[self.agent.brain as usize];
                let before = picked.clone();
                let known = all.iter().find(|m| m.0 == before).map(|m| m.1.as_str());
                let shown = known.unwrap_or(if before.is_empty() { "Automatic" } else { &before });
                egui::ComboBox::from_id_salt("model").width(96.0).selected_text(clip(shown, 16)).show_ui(ui, |ui| {
                    if all.is_empty() {
                        ui.label("No model that can see the screen");
                    }
                    for (id, name) in &all {
                        ui.selectable_value(picked, id.clone(), name);
                    }
                });
                if *picked != before {
                    self.agent.restart();
                    self.save();
                }
            }
            ui.color_edit_button_srgb(&mut self.set.text).on_hover_text("Caption text");
            ui.color_edit_button_srgb(&mut self.set.back).on_hover_text("Caption background");
        });
        ui.horizontal(|ui| {
            motion::switch(ui, &mut self.set.aloud, "Read aloud", true).on_hover_text("Speak replies when you talk");
            let mut s = self.app.lock();
            motion::switch(ui, &mut s.auto_send, "Auto-send", true).on_hover_text("Send speech right away");
        });
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let (keys, picking) = { let s = self.app.lock(); (s.talk_keys.clone(), s.picking) };
            ui.label("Push to talk");
            let text = if picking { "Press a key...".into() } else if keys.is_empty() { "Off".into() } else { clip(&push::name(&keys), 26) };
            let tip = "Hold it in any app to talk, and let go to send. Click to change it: press a key, a few keys together, or a side button of the mouse. Escape keeps the old one. The key still does its usual job too";
            if motion::button(ui, text, picking, false).on_hover_text(tip).clicked() {
                self.app.lock().picking = !picking;
                if let Some(id) = ui.memory(|m| m.focused()) {
                    ui.memory_mut(|m| m.surrender_focus(id)); // or the key would be typed as well
                }
            }
            if !keys.is_empty() && !picking && motion::button(ui, "Turn off", false, false).clicked() {
                self.app.lock().talk_keys.clear();
            }
        });
        ui.horizontal(|ui| {
            let mut s = self.app.lock();
            let mut stop = !s.no_stops;
            if motion::switch(ui, &mut stop, "Stop if risky", true).on_hover_text("Ask before sending, buying, deleting and similar. If this is off, Claude does those without asking").changed() {
                s.no_stops = !stop;
                s.ask_everything &= stop;
            }
            motion::switch(ui, &mut s.ask_everything, "Ask always", stop).on_hover_text("Ask before every step, not only risky ones");
        });
        ui.horizontal(|ui| {
            let mut s = self.app.lock();
            motion::switch(ui, &mut s.always_welcome, "Always let Claude use this PC", true).on_hover_text("New chats can see your screen and use the mouse and keyboard without asking first. After Stop it still asks");
        });
        ui.horizontal(|ui| {
            let mut s = self.app.lock();
            let tip = "Your clicks and typing no longer stop it. It has its own clicks, so your mouse stays yours. For games, dragging and shortcuts it borrows your mouse or keyboard for a moment. Stop and Escape twice still work";
            motion::switch(ui, &mut s.alongside, "Work while I use the PC", true).on_hover_text(tip);
        });
        ui.horizontal(|ui| {
            let tip = "Others see Paraglide when you share or record your screen, with what you type in it. It blinks there when the AI takes a screenshot. The AI itself never sees it";
            let mut on = crate::shot::shared();
            motion::switch(ui, &mut on, "Show in screen shares", true).on_hover_text(tip);
            crate::shot::share(on);
        });
        ui.horizontal(|ui| {
            if motion::button(ui, "New chat", false, false).clicked() {
                self.agent.new_chat();
                self.app.lock().caption = None;
                self.app.lock().listener = None;
                self.settings = false;
                self.sound = None;
            }
            if motion::button(ui, "Sound", false, false).on_hover_text("Pick the microphone and the speaker").clicked() {
                self.open_sound();
            }
            if brain == Brain::Ollama && motion::button(ui, "Sign in", false, false).on_hover_text("Only for models in Ollama's cloud").clicked() && let Err(e) = brain::ollama_sign_in() {
                self.app.log(Who::Note, format!("{e:#}"));
            }
            if motion::button(ui, "Quit", false, false).clicked() {
                self.save();
                (self.quitting, self.visible) = (true, false);
            }
            if brain != Brain::Ollama {
                ui.label(RichText::new("Esc twice stops").small().weak()).on_hover_text("Ctrl+Alt+Space shows or hides. Ctrl+Alt+D switches voice and typing.");
            }
        });
    }

    fn input_ui(&mut self, ui: &mut egui::Ui, busy: bool, listening: bool) {
        let (mut send, mut mic, mut gear) = (false, false, false);
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                send = icon(ui, Icon::Send, WHITE, INK, "Send");
                let (fill, ink) = if listening { (CORAL, WHITE) } else { (Color32::from_white_alpha(35), WHITE) };
                mic = icon(ui, Icon::Mic, fill, ink, if listening { "Mute" } else { "Speak" });
                gear = icon(ui, Icon::More, Color32::from_white_alpha(35), WHITE, "Settings");
                let mut draft = self.app.lock().draft.clone();
                let new_line = egui::KeyboardShortcut::new(egui::Modifiers::SHIFT, egui::Key::Enter);
                let hint = if busy { "Add to the task or change it" } else { &format!("What should {} do?", self.agent.brain.name()) };
                let rows = draft.lines().count().clamp(1, 5);
                let edit = egui::TextEdit::multiline(&mut draft)
                    .desired_rows(rows)
                    .desired_width(ui.available_width())
                    .font(FontId::proportional(12.0))
                    .frame(Frame::NONE)
                    .hint_text(RichText::new(hint).color(Color32::from_white_alpha(190)))
                    .return_key(new_line);
                let r = ui.add(edit);
                if std::mem::take(&mut self.focus) {
                    r.request_focus();
                }
                send |= r.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift);
                self.app.lock().draft = draft;
            });
        });
        if send {
            self.submit();
        }
        if mic {
            self.mic(!listening);
        }
        if gear {
            self.settings = !self.settings;
            find_models(&self.app);
            self.sound = None;
            self.save();
        }
    }
}

#[derive(Clone, Copy)]
enum Icon {
    Send,
    Mic,
    More,
    Close,
}

fn icon(ui: &mut egui::Ui, which: Icon, fill: Color32, ink: Color32, tip: &str) -> bool {
    let (rect, r) = ui.allocate_exact_size(vec2(21.0, 21.0), Sense::click());
    let (p, c, line) = (ui.painter(), rect.center(), Stroke::new(1.6, ink));
    let ctx = ui.ctx();
    let hover = motion::fade(ctx, r.id.with("hover"), r.hovered());
    let press = motion::fade(ctx, r.id.with("press"), r.is_pointer_button_down_on());
    p.circle_filled(c, 10.0 + 0.8 * hover - 1.4 * press, motion::tint(ctx, r.id.with("fill"), fill));
    p.circle_filled(c, 10.0 + 0.8 * hover - 1.4 * press, Color32::from_white_alpha((28.0 * hover) as u8));
    match which {
        Icon::Send => {
            p.line_segment([c + vec2(0.0, 5.0), c + vec2(0.0, -5.0)], line);
            p.line_segment([c + vec2(-4.0, -1.0), c + vec2(0.0, -5.0)], line);
            p.line_segment([c + vec2(4.0, -1.0), c + vec2(0.0, -5.0)], line);
        }
        Icon::Mic => {
            p.rect_filled(egui::Rect::from_center_size(c + vec2(0.0, -2.0), vec2(5.0, 8.5)), 2.5, ink);
            let cup = (0..=8).map(|i| c + vec2(0.0, -1.0) + Vec2::angled(i as f32 * std::f32::consts::PI / 8.0) * 4.8).collect();
            p.add(egui::Shape::line(cup, Stroke::new(1.3, ink)));
            p.line_segment([c + vec2(0.0, 3.8), c + vec2(0.0, 6.5)], line);
        }
        Icon::Close => {
            p.line_segment([c + vec2(-3.4, -3.4), c + vec2(3.4, 3.4)], line);
            p.line_segment([c + vec2(-3.4, 3.4), c + vec2(3.4, -3.4)], line);
        }
        Icon::More => {
            for x in [-4.0, 0.0, 4.0] {
                p.circle_filled(c + vec2(x, 0.0), 1.4, ink);
            }
        }
    }
    r.on_hover_text(tip).clicked()
}

/// The lightning bolt of speed mode.
fn bolt(p: &egui::Painter, c: Pos2, k: f32, color: Color32) {
    for part in [[vec2(2.5, -9.5), vec2(-5.5, 1.5), vec2(0.8, 1.5)], [vec2(-2.5, 9.5), vec2(5.5, -1.5), vec2(-0.8, -1.5)]] {
        p.add(egui::Shape::convex_polygon(part.map(|v| c + v * k).to_vec(), color, Stroke::new(0.8 * k, color)));
    }
}

const GOLD: Color32 = Color32::from_rgb(255, 204, 64);

/// How far apart the models are below the slider.
const GAP: f32 = 48.0;

/// The icon of each model. `k` is its size, `beat` how far it is in its bounce.
fn mark(p: &egui::Painter, brain: Brain, logo: egui::TextureId, c: Pos2, k: f32, spin: f32, beat: f32) {
    let around = |i: usize| spin + i as f32 * std::f32::consts::TAU / 6.0;
    match brain {
        Brain::Claude => {
            for (reach, size, color) in [
                (12.0, 10.5, Color32::from_rgba_unmultiplied(217, 119, 87, 70)),
                (10.5, 9.0, CORAL),
                (7.0, 7.0, Color32::from_rgb(236, 154, 120)),
            ] {
                for i in 0..6 {
                    p.circle_filled(c + Vec2::angled(around(i)) * (reach + beat) * k, size * k, color);
                }
            }
            p.circle_filled(c, 8.0 * k, Color32::from_rgb(248, 196, 168));
            let arrow = [vec2(-4.0, -5.5), vec2(5.5, 0.5), vec2(-3.0, 5.5)].map(|v| c + v * k).to_vec();
            p.add(egui::Shape::convex_polygon(arrow, INK, Stroke::new(1.5 * k, WHITE)));
        }
        Brain::ChatGpt => {
            p.circle_filled(c, (21.5 + beat) * k, Color32::from_white_alpha(60));
            p.circle_filled(c, (19.5 + 0.5 * beat) * k, WHITE);
            let mut m = egui::Mesh::with_texture(logo);
            let half = (13.0 + 0.4 * beat) * k;
            m.add_rect_with_uv(egui::Rect::from_center_size(c, Vec2::splat(2.0 * half)), egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::BLACK);
            m.rotate(egui::emath::Rot2::from_angle(spin), c);
            p.add(m);
        }
        // A llama. It nods instead of spinning.
        Brain::Ollama => {
            let c = c + vec2(0.0, (1.5 + 1.2 * beat) * k);
            let oval = |x: f32, y: f32, w: f32, h: f32, color: Color32| {
                p.add(egui::Shape::ellipse_filled(c + vec2(x, y) * k, vec2(w, h) * k, color));
            };
            for x in [-8.0, 8.0] {
                oval(x, -14.5, 4.6, 9.0, WHITE);
                oval(x, -14.0, 2.0, 5.5, Color32::from_rgb(170, 165, 165));
            }
            oval(0.0, 1.0, 16.0, 17.5, WHITE);
            for x in [-8.5, 8.5] {
                oval(x, -2.5, 2.1, 2.4, INK);
            }
            oval(0.0, 4.5, 7.6, 5.8, Color32::from_rgb(214, 208, 206));
            oval(0.0, 3.0, 2.2, 1.6, INK);
            p.line_segment([c + vec2(0.0, 4.0) * k, c + vec2(0.0, 7.0) * k], Stroke::new(1.3 * k, INK));
        }
    }
}

const DARK: Color32 = Color32::from_rgb(22, 22, 24);
const PAD: Margin = Margin::symmetric(12, 6);

impl eframe::App for Panel {
    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    /// Also runs while hidden, so voice, shortcuts and questions keep working.
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.hear();
        self.read_aloud();
        // Escape twice stops the tools at once. This ends Claude's turn too.
        if self.app.stopped() && self.app.lock().busy {
            self.stop();
        }
        if !self.app.lock().busy && !self.app.app_active() {
            pointer::hide();
        }
        let (window, talk, question, listening) = {
            let mut s = self.app.lock();
            (std::mem::take(&mut s.toggle_window) || (std::mem::take(&mut s.show) && !self.visible), std::mem::take(&mut s.toggle_voice), s.pending.is_some(), s.listening)
        };
        // Push to talk. If the mic is on already, there is nothing to do.
        let held = self.app.held.load(Ordering::SeqCst);
        if held && !self.pushed && !listening && !talk {
            voice::hush();
            (self.pushed, self.spoke) = (true, true);
            self.mic(true);
        } else if !held && self.pushed {
            self.mic(false);
            self.pushed = false;
        }
        let keys = self.app.lock().talk_keys.clone();
        if keys != self.keys {
            self.keys = keys;
            Panel::save(self);
        }
        if talk {
            self.mic(!listening);
            self.open = true;
            self.focus = listening;
        }
        let show = !self.quitting && if window { !self.visible } else { self.visible || question || talk || self.pushed };
        if show != self.visible || (window && question) {
            self.visible = show || (question && !self.quitting);
            if self.visible && !self.shown {
                self.shown = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            }
            if window && self.visible {
                self.open = true;
                self.focus = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
        }
        // It has faded out.
        if !self.visible && self.shown && self.seen <= 0.0 {
            self.shown = false;
            blur::watch(None, || {});
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
        if self.quitting && !self.shown {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if !(self.visible && self.open && self.settings) {
            self.app.lock().picking = false;
            self.sound = None; // lets go of the microphone
        }
        ctx.request_repaint_after(Duration::from_millis(if !self.shown { 200 } else if listening || self.app.lock().busy { 16 } else { 33 }));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let (status, busy, listening, need_login, heard, pending, caption, doing, lookup) = {
            let s = self.app.lock();
            let p = s.pending.as_ref().map(|p| (p.what.clone(), p.why.clone()));
            let c = s.caption.clone().filter(|(_, t, at)| at.elapsed().as_secs() < 8 + t.len() as u64 / 12);
            let d = s.log.last().filter(|(w, _)| *w == Who::Action).map(|(_, t)| t.clone());
            let by_app = !s.busy && s.app_active();
            let status = if s.busy || by_app || p.is_some() || s.status == "Stopped" { s.status.clone() } else { "Ready".into() };
            (status, s.busy || by_app, s.listening, s.need_login && !by_app && !s.via_app, s.heard.clone(), p, c, d, s.lookup.clone().filter(|_| s.busy || by_app))
        };
        self.refresh_glass(&ctx);
        let glass = Glass { picture: self.glass.as_ref().map(|g| g.id()), covers: self.covers, light: self.light.clone() };
        self.seen = (self.seen + motion::dt(&ctx) / if self.visible { 0.18 } else { -0.13 }).clamp(0.0, 1.0);
        if self.seen < 1.0 {
            ctx.request_repaint();
        }
        let want = if let Some((what, why)) = pending.clone() {
            Some(Bubble::Ask(what, why))
        } else if !heard.is_empty() {
            Some(Bubble::Heard(clip(&heard, 200)))
        } else if let Some((what, sites)) = lookup {
            Some(Bubble::Look(clip(&what, 160), sites))
        } else {
            caption.map(|(who, text, _)| Bubble::Say(who, text))
        };
        let (bubble, clear) = self.bubble.step(&ctx, want, |a, b| a == b || matches!((a, b), (Bubble::Heard(_), Bubble::Heard(_)) | (Bubble::Look(..), Bubble::Look(..))));
        let joining = motion::fade(&ctx, ui.scope_id().with("joining"), need_login);
        let opened = motion::fade(&ctx, ui.scope_id().with("opened"), self.open);
        let menu = motion::fade(&ctx, ui.scope_id().with("menu"), self.settings);
        if menu == 0.0 {
            self.page = Swap::default();
        }
        let wide = opened > 0.0 || bubble.is_some() || joining > 0.0;
        let needs = if wide { WIDE } else if self.near || self.sliding || self.morph > 0.0 { ROOMY } else { NARROW };
        // The contents stay in the middle until the window has shrunk.
        let width = needs.max(self.size.x);

        let drop = 14.0 * (1.0 - self.seen);
        let area = egui::Rect::from_min_size(pos2(0.0, -drop), vec2(width, 2000.0));
        let used = ui.scope_builder(egui::UiBuilder::new().max_rect(area).layout(motion::centred()), |ui| {
            ui.set_width(width);
            ui.multiply_opacity(self.seen);
            ui.spacing_mut().item_spacing.y = 0.0;
            self.blob(ui, busy, listening, &glass);
            ui.add_space(4.0);

            // The status pill, with Stop inside it.
            let effort = if self.agent.quick && !self.steering { "Speed mode".into() } else { format!("Effort: {}", EFFORT[self.set.effort.unwrap_or(0)].1) };
            let sliding = self.morph > 0.35;
            let word = if self.aim == Some(Pick::Speed) { format!("Speed mode {}", if self.agent.quick { "off" } else { "on" }) } else if let Some(b) = self.aim { b.name().into() } else if sliding { effort } else if status == "Ready" && listening { "Listening".into() } else { status };
            let busy = busy && !sliding;
            let (word, plain) = self.word.step(&ctx, Some(word), |a, b| a == b);
            let galley = ui.painter().layout_no_wrap(word.unwrap_or_default(), FontId::proportional(10.5), WHITE);
            let stop = motion::fade(&ctx, ui.scope_id().with("stopping"), busy);
            let w = motion::glide(&ctx, ui.scope_id().with("pill"), galley.size().x + if busy { 34.0 } else { 20.0 });
            let (rect, _) = ui.allocate_exact_size(vec2(w, 19.0), Sense::hover());
            let at = ui.painter().add(egui::Shape::Noop);
            glass.paint(ui.painter(), at, rect, 9, DARK);
            let inside = ui.painter().with_clip_rect(rect);
            let x = rect.center().x - 7.0 * stop - galley.size().x / 2.0;
            inside.galley(pos2(x, rect.center().y - galley.size().y / 2.0), galley, WHITE.gamma_multiply(plain));
            let b = egui::Rect::from_center_size(pos2(rect.right() - 12.0, rect.center().y), vec2(18.0, 18.0));
            let over = if busy {
                let r = ui.interact(b, ui.scope_id().with("stop"), Sense::click()).on_hover_text("Stop (or press Escape twice)");
                if r.clicked() {
                    self.stop();
                }
                r.hovered()
            } else {
                false
            };
            if stop > 0.0 {
                let red = motion::fade(&ctx, ui.scope_id().with("red"), over);
                let fill = Color32::from_white_alpha(50).lerp_to_gamma(Color32::from_rgb(190, 50, 50), red);
                inside.circle_filled(b.center(), (7.5 + 0.6 * red) * stop, fill);
                inside.rect_filled(egui::Rect::from_center_size(b.center(), Vec2::splat(6.0 * stop)), 1.0, WHITE.gamma_multiply(stop));
            }

            let drawn = crate::draw::showing();
            if drawn {
                ctx.request_repaint_after(std::time::Duration::from_millis(250));
            }
            let drawn = motion::fade(&ctx, ui.scope_id().with("drawn"), drawn);
            ui.add_space(4.0 * drawn);
            glass.card(ui, "drawn", DARK, 14, Margin::symmetric(5, 4), drawn, |ui| {
                ui.set_width(92.0);
                if motion::button(ui, "Clear drawing", false, false).on_hover_text("Take the AI's drawing off the screen").clicked() {
                    crate::draw::clear();
                }
            });

            ui.add_space(4.0 * joining);
            glass.card(ui, "login", DARK, 16, PAD, joining, |ui| {
                ui.set_width(180.0);
                let (brain, missing) = (self.agent.brain, self.app.lock().missing);
                let (what, button) = brain::card(brain, missing);
                ui.label(RichText::new(what).size(12.0));
                if ui.add(egui::Button::new(RichText::new(button).size(12.0).color(WHITE)).fill(CORAL)).clicked() {
                    match brain::connect(brain, missing) {
                        Ok(next) => self.app.log(Who::Note, next),
                        Err(e) => self.app.log(Who::Note, format!("{e:#}")),
                    }
                }
            });

            ui.add_space(4.0 * clear);
            match &bubble {
                Some(Bubble::Ask(what, why)) => glass.card(ui, "ask", DARK, 16, PAD, clear, |ui| {
                    ui.set_width(WIDE - 26.0);
                    ui.label(RichText::new("Is this OK?").strong().size(12.5).color(Color32::from_rgb(255, 170, 135)));
                    egui::ScrollArea::vertical().id_salt("what").max_height(130.0).show(ui, |ui| {
                        ui.label(RichText::new(what).size(12.0));
                    });
                    ui.label(RichText::new(format!("Stopped because {why}")).small().color(SOFT));
                    // A click only counts for the question that can be read, not one that is still fading.
                    let ready = clear > 0.9 && pending.as_ref().is_some_and(|p| p.0 == *what && p.1 == *why);
                    ui.horizontal(|ui| {
                        ui.add_space((ui.available_width() - 149.0).max(0.0) / 2.0);
                        for (name, fill, ink, yes) in [("Dismiss", Color32::from_white_alpha(40), WHITE, false), ("Approve", WHITE, INK, true)] {
                            let text = RichText::new(name).size(12.0);
                            if motion::paint_button(ui, text.into(), fill, ink, vec2(72.0, 24.0), true).clicked() && ready {
                                self.app.answer(yes);
                            }
                        }
                    });
                    if listening {
                        ui.label(RichText::new("Or say \"approve\" or \"no\"").small().color(SOFT));
                    }
                }),
                Some(Bubble::Heard(heard)) => glass.card(ui, "heard", DARK, 16, PAD, clear, |ui| {
                    let line = ui.painter().layout_no_wrap(heard.clone(), FontId::proportional(12.5), WHITE);
                    ui.set_width((line.size().x + 28.0).min(WIDE - 26.0));
                    ui.horizontal(|ui| {
                        let room = ui.available_width() - 26.0;
                        ui.vertical(|ui| {
                            ui.set_width(room);
                            ui.add(egui::Label::new(RichText::new(heard).size(12.5)).wrap());
                        });
                        if icon(ui, Icon::Close, Color32::from_white_alpha(35), WHITE, "Forget what I said") {
                            self.forget();
                        }
                    });
                }),
                Some(Bubble::Look(what, sites)) => glass.card(ui, "look", DARK, 16, PAD, clear, |ui| {
                    let line = ui.painter().layout_no_wrap(what.clone(), FontId::proportional(12.5), WHITE);
                    ui.set_width((line.size().x + 34.0).clamp(130.0, WIDE - 26.0));
                    ui.horizontal(|ui| {
                        let (rect, _) = ui.allocate_exact_size(vec2(21.0, 21.0), Sense::hover());
                        // The magnifying glass moves in a small circle while it searches.
                        let turn = Vec2::angled(ui.input(|i| i.time) as f32 * 3.5) * 1.3;
                        let (p, c) = (ui.painter(), rect.center());
                        p.circle_filled(c, 10.0, CORAL);
                        p.circle_stroke(c + turn + vec2(-1.2, -1.2), 3.7, Stroke::new(1.6, WHITE));
                        p.line_segment([c + turn + vec2(1.6, 1.6), c + turn + vec2(4.8, 4.8)], Stroke::new(1.8, WHITE));
                        ui.ctx().request_repaint();
                        let room = ui.available_width();
                        ui.vertical(|ui| {
                            ui.set_width(room);
                            ui.label(RichText::new("Looking up").small().color(SOFT));
                            ui.add(egui::Label::new(RichText::new(what).size(12.5).color(WHITE)).wrap());
                            if !sites.is_empty() {
                                ui.add(egui::Label::new(RichText::new(sites).small().color(SOFT)).truncate());
                            }
                        });
                    });
                }),
                Some(Bubble::Say(who, text)) => {
                    let [r, g, b] = self.set.back;
                    let [tr, tg, tb] = self.set.text;
                    let long = text.len() > 90;
                    let (fill, ink, size) = match who {
                        Who::Claude => (Color32::from_rgb(r, g, b), Color32::from_rgb(tr, tg, tb), if long { 12.5 } else { 15.0 }),
                        Who::You => (DARK, SOFT, 11.5),
                        _ => (Color32::from_rgb(70, 42, 20), WHITE, 11.5),
                    };
                    glass.card(ui, "say", fill, 16, PAD, clear, |ui| {
                        let line = ui.painter().layout_no_wrap(text.clone(), FontId::proportional(size), ink);
                        ui.set_width((line.size().x + 2.0).min(WIDE - 26.0));
                        egui::ScrollArea::vertical().id_salt("caption").max_height(260.0).show(ui, |ui| {
                            ui.add(egui::Label::new(RichText::new(text).size(size).color(ink)).wrap());
                        });
                    });
                }
                None => {}
            }

            ui.add_space(4.0 * opened);
            glass.card(ui, "input", DARK, 18, Margin::symmetric(9, 5), opened, |ui| {
                ui.set_width(WIDE - 20.0);
                if let (true, Some(d)) = (busy, &doing) {
                    ui.label(RichText::new(clip(d, 52)).small().color(SOFT));
                }
                self.input_ui(ui, busy, listening);
                motion::reveal(ui, "menu", menu, Layout::top_down(Align::Min), |ui| {
                    ui.scope(|ui| {
                        ui.set_width(WIDE - 20.0);
                        ui.separator();
                        self.settings_ui(ui);
                    })
                    .response
                    .rect
                });
            });
        });
        // Leave room for the colour picker, which opens below the settings.
        let extra = if self.settings && egui::Popup::is_any_open(&ctx) { 260.0 } else { 6.0 };
        self.fit(&ctx, vec2(needs, (used.response.rect.height() + extra).ceil()));
        self.place(&ctx);
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        self.save();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs the icon alone, without a window, with a pretend mouse.
    struct Mouse {
        ctx: egui::Context,
        panel: Panel,
        now: f64,
    }

    impl Mouse {
        fn new() -> Self {
            let ctx = egui::Context::default();
            let mut panel = Panel::new(&ctx, App::default(), 0, String::new());
            (panel.set.effort, panel.open) = (Some(0), false);
            panel.set.in_app = [true, false];
            panel.choose(Brain::Claude, true);
            panel.app.lock().new_effort = None;
            let mut m = Mouse { ctx, panel, now: 0.0 };
            m.run(0.1, vec![]);
            m
        }
        fn run(&mut self, seconds: f64, mut events: Vec<egui::Event>) {
            let end = self.now + seconds;
            while self.now < end {
                self.now += 0.016;
                let input = egui::RawInput {
                    time: Some(self.now),
                    events: std::mem::take(&mut events),
                    screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, vec2(290.0, 60.0))),
                    ..Default::default()
                };
                let glass = Glass::default();
                let panel = &mut self.panel;
                let mut out = self.ctx.run_ui(input, |ui| {
                    let area = egui::Rect::from_min_size(Pos2::ZERO, vec2(290.0, 60.0));
                    ui.scope_builder(egui::UiBuilder::new().max_rect(area), |ui| panel.blob(ui, false, false, &glass));
                });
                out.textures_delta.clear();
            }
        }
        fn go(&mut self, x: f32) {
            self.run(0.05, vec![egui::Event::PointerMoved(pos2(x, 25.0))]);
        }
        fn button(&mut self, x: f32, pressed: bool, then: f64) {
            let e = egui::Event::PointerButton { pos: pos2(x, 25.0), button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            self.run(then, vec![e]);
        }
    }

    #[test]
    fn holding_the_key_switches_the_mic_on() {
        let mut m = Mouse::new();
        let mut frame = eframe::Frame::_new_kittest();
        let (app, ctx) = (m.panel.app.clone(), m.ctx.clone());
        assert_eq!(app.lock().talk_keys, m.panel.keys);
        let mut hold = |p: &mut Panel, on: bool| {
            app.held.store(on, Ordering::SeqCst);
            eframe::App::logic(p, &ctx, &mut frame);
            app.lock().listening
        };
        m.panel.open = false;
        m.panel.visible = false;
        assert!(hold(&mut m.panel, true) && m.panel.pushed && m.panel.visible && !m.panel.open);
        assert!(hold(&mut m.panel, true));
        assert!(!hold(&mut m.panel, false) && !m.panel.pushed && m.panel.spoke);
        // It does not switch off a mic that was on already.
        m.panel.app.lock().listening = true;
        assert!(hold(&mut m.panel, true) && !m.panel.pushed);
        assert!(hold(&mut m.panel, false));
    }

    /// The whole panel in a window that follows its size, with the text box closed.
    #[test]
    fn the_hold_menu_fits_while_closed() {
        for spot in 0..3 {
            let mut m = Mouse::new();
            m.panel.spot = spot;
            let mut frame = eframe::Frame::_new_kittest();
            // On the screen, like a real mouse. Only its place in the window changes when the window moves.
            let (mut mouse, mut down, mut was) = (pos2(-500.0, -500.0), false, false);
            let mut icon = None;
            for i in 0..150 {
                let (at, size) = m.panel.placed.unwrap_or((Pos2::ZERO, vec2(NARROW, 90.0)));
                let centre = at + vec2(size.x / 2.0, 25.0);
                if i == 30 {
                    assert_eq!(size.x, NARROW, "small until the mouse is there");
                    icon = Some(centre);
                    mouse = centre + vec2(4.0, 3.0);
                }
                if let Some(c) = icon {
                    assert!((c - centre).abs().max_elem() <= 1.0, "spot {spot}: the icon moved from {c:?} to {centre:?}");
                }
                down = down || i == 45;
                let p = mouse - at.to_vec2();
                let mut events = vec![egui::Event::PointerMoved(p)];
                if down && !was {
                    events.push(egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
                }
                was = down;
                m.now += 0.016;
                let input = egui::RawInput { time: Some(m.now), events, screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, size)), ..Default::default() };
                let panel = &mut m.panel;
                let mut out = m.ctx.run_ui(input, |ui| eframe::App::ui(panel, ui, &mut frame));
                out.textures_delta.clear();
            }
            let (_, size) = m.panel.placed.unwrap();
            assert!(m.panel.sliding && m.panel.morph == 1.0 && !m.panel.steering, "holding still picks nothing");
            assert!(size.x >= GAP * 4.0 + 2.0 && size.x >= 170.0 + 34.0 && size.y >= 50.0 + 38.0 + 23.0, "cut off: {size:?}");
        }
    }

    #[test]
    fn a_click_opens_and_a_quick_drag_moves() {
        let mut m = Mouse::new();
        m.go(145.0);
        m.button(145.0, true, 0.05);
        m.button(145.0, false, 0.1);
        assert!(m.panel.open && !m.panel.sliding && m.panel.morph == 0.0);
        m.button(145.0, true, 0.05);
        m.go(190.0);
        assert!(m.panel.dragging && !m.panel.sliding);
        assert_eq!(m.panel.set.effort, Some(0));
    }

    #[test]
    fn holding_the_icon_sets_the_effort() {
        let mut m = Mouse::new();
        m.go(145.0);
        m.button(145.0, true, 0.45);
        assert!(m.panel.sliding && m.panel.morph > 0.0 && m.panel.morph < 1.0, "halfway: {}", m.panel.morph);
        m.run(1.0, vec![]);
        assert!(m.panel.morph == 1.0 && !m.panel.dragging);
        assert_eq!(m.panel.set.effort, Some(0), "holding still changes nothing");
        m.go(185.0);
        assert_eq!(m.panel.set.effort, Some(3));
        m.go(400.0);
        m.button(400.0, false, 0.05);
        assert!(!m.panel.sliding && !m.panel.open && !m.panel.dragging);
        assert_eq!((m.panel.set.effort, m.panel.agent.effort), (Some(4), "max"));
        assert_eq!(m.panel.app.lock().new_effort, Some("max"));
        m.run(0.6, vec![]);
        assert_eq!(m.panel.morph, 0.0);
    }

    #[test]
    fn a_model_is_picked_below_the_slider() {
        let mut m = Mouse::new();
        m.go(145.0);
        m.button(145.0, true, 0.8);
        let to = |m: &mut Mouse, x: f32, y: f32| m.run(0.1, vec![egui::Event::PointerMoved(pos2(x, y))]);
        // Past the slider on the way, which must not count.
        to(&mut m, 185.0, 40.0);
        assert_eq!(m.panel.set.effort, Some(3));
        to(&mut m, 145.0 + GAP / 2.0, 68.0);
        assert!(m.panel.aim == Some(Pick::Model(Brain::Ollama)) && m.panel.set.effort == Some(0));
        to(&mut m, 145.0 - GAP / 2.0, 68.0);
        let up = egui::Event::PointerButton { pos: pos2(145.0 - GAP / 2.0, 68.0), button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() };
        m.run(0.6, vec![up]);
        assert!(m.panel.agent.brain == Brain::ChatGpt && m.panel.aim.is_none() && m.panel.set.effort == Some(0));
        let (via, brain) = { let s = m.panel.app.lock(); (s.via_app, s.brain) };
        assert!(!via && brain == Brain::ChatGpt && !m.panel.open && !m.panel.sliding);
        // Back to Claude, the way it was used before.
        m.panel.choose(Brain::Claude, true);
        assert!(m.panel.app.lock().via_app);
        m.panel.choose(Brain::ChatGpt, true);
        assert!(m.panel.app.lock().via_app && m.panel.set.in_app == [true, true]);
        m.panel.choose(Brain::Ollama, false);
        assert!(!m.panel.app.lock().via_app && m.panel.set.in_app == [true, true]);
    }

    #[test]
    fn speed_mode_switches_on_and_off() {
        let mut m = Mouse::new();
        m.panel.set_effort(3);
        m.go(145.0);
        let drop_on_bolt = |m: &mut Mouse| {
            m.button(145.0, true, 0.8);
            let pos = pos2(145.0 + 1.5 * GAP, 68.0);
            m.run(0.1, vec![egui::Event::PointerMoved(pos)]);
            assert!(m.panel.aim == Some(Pick::Speed));
            m.run(0.6, vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() }]);
            m.run(0.1, vec![egui::Event::PointerMoved(pos2(145.0, 25.0))]);
        };
        let state = |m: &Mouse| {
            let s = m.panel.app.lock();
            (m.panel.agent.quick, s.quick, s.new_effort, m.panel.set.effort)
        };
        drop_on_bolt(&mut m);
        assert_eq!(state(&m), (true, true, Some("low"), Some(3)));
        // The level from before is back.
        drop_on_bolt(&mut m);
        assert_eq!(state(&m), (false, false, Some(EFFORT[3].0), Some(3)));
        // Picking a level ends it too.
        m.panel.set_quick(true);
        m.panel.set_effort(1);
        assert_eq!(state(&m), (false, false, Some(EFFORT[1].0), Some(1)));
    }

    #[test]
    fn letting_go_without_moving_keeps_the_level() {
        let mut m = Mouse::new();
        m.go(145.0);
        m.button(145.0, true, 0.6);
        m.button(145.0, false, 0.6);
        assert!(!m.panel.open && m.panel.morph == 0.0);
        assert_eq!((m.panel.set.effort, m.panel.app.lock().new_effort), (Some(0), None));
    }
}
