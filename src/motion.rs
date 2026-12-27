//! Smooth movement for everything in the panel. A change halfway through carries on from where things are.

use eframe::egui::{Align, Color32, Context, CursorIcon, FontId, Id, Layout, Rect, Response, Sense, Stroke, TextWrapMode, Ui, UiBuilder, Vec2, WidgetText, pos2, vec2};

/// Seconds since the last frame. A long pause does not make things jump.
pub fn dt(ctx: &Context) -> f32 {
    ctx.input(|i| i.stable_dt).min(0.034)
}

fn follow(ctx: &Context, id: Id, goal: f32, speed: f32, close: f32) -> f32 {
    let now = ctx.data(|d| d.get_temp::<f32>(id)).unwrap_or(goal);
    let next = now + (goal - now) * (1.0 - (-dt(ctx) * speed).exp());
    let next = if (goal - next).abs() < close { goal } else { next };
    if next != goal {
        ctx.request_repaint();
    }
    ctx.data_mut(|d| d.insert_temp(id, next));
    next
}
/// Moves a length towards `goal`, fast at first and then slowing down.
pub fn glide(ctx: &Context, id: Id, goal: f32) -> f32 {
    follow(ctx, id, goal, 17.0, 0.3)
}
/// The same for something that goes from 0 to 1.
pub fn fade(ctx: &Context, id: Id, on: bool) -> f32 {
    follow(ctx, id, on as u8 as f32, 17.0, 0.004)
}
/// The same for small numbers such as a size of 1.06 or a speed.
pub fn drift(ctx: &Context, id: Id, goal: f32) -> f32 {
    follow(ctx, id, goal, 12.0, 0.002)
}

/// Shows one thing at a time. The old one fades out before the new one fades in.
pub struct Swap<T> {
    shown: Option<T>,
    seen: f32,
}
impl<T> Default for Swap<T> {
    fn default() -> Self {
        Swap { shown: None, seen: 0.0 }
    }
}
impl<T: Clone> Swap<T> {
    /// What shows now, left as it is.
    pub fn now(&self) -> (Option<T>, f32) {
        (self.shown.clone(), self.seen)
    }

    /// `same` says whether the new one can replace the old one without a fade.
    pub fn step(&mut self, ctx: &Context, want: Option<T>, same: impl Fn(&T, &T) -> bool) -> (Option<T>, f32) {
        if self.shown.is_none() {
            self.seen = 0.0;
            self.shown = want.clone();
        }
        let stays = matches!((&self.shown, &want), (Some(a), Some(b)) if same(a, b));
        let step = dt(ctx) / 0.13;
        if stays {
            self.shown = want;
            self.seen = (self.seen + step).min(1.0);
        } else {
            self.seen = (self.seen - step * 1.3).max(0.0);
            if self.seen == 0.0 {
                self.shown = want;
            }
        }
        if self.shown.is_some() && (self.seen < 1.0 || !stays) {
            ctx.request_repaint();
        }
        (self.shown.clone(), self.seen * self.seen * (3.0 - 2.0 * self.seen))
    }
}

/// Unfolds what `add` draws. `seen` goes from 0 to 1. Its size follows the contents smoothly.
pub fn reveal(ui: &mut Ui, id: &str, seen: f32, layout: Layout, add: impl FnOnce(&mut Ui) -> Rect) -> Rect {
    let (ctx, id) = (ui.ctx().clone(), ui.scope_id().with(id));
    if seen <= 0.0 {
        ctx.data_mut(|d| {
            d.remove::<Vec2>(id);
            d.remove::<f32>(id.with("w"));
            d.remove::<f32>(id.with("h"));
        });
        return Rect::NOTHING;
    }
    let known = ctx.data(|d| d.get_temp::<Vec2>(id));
    // The first time, it is drawn unseen to find out how big it is.
    let size = known.map_or(Vec2::ZERO, |k| vec2(glide(&ctx, id.with("w"), k.x), glide(&ctx, id.with("h"), k.y) * seen));
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let all = ui.max_rect();
    let area = Rect::from_min_size(pos2(all.left(), rect.top() - 7.0 * (1.0 - seen)), vec2(all.width(), 2000.0));
    let mut child = ui.new_child(UiBuilder::new().id_salt(id).max_rect(area).layout(layout));
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    child.multiply_opacity(seen);
    let natural = add(&mut child).size();
    if known != Some(natural) {
        ctx.data_mut(|d| d.insert_temp(id, natural));
        ctx.request_repaint();
    }
    rect
}

/// A button whose colour and size move smoothly. `on` marks the picked one of a group.
pub fn button(ui: &mut Ui, text: impl Into<WidgetText>, on: bool, wide: bool) -> Response {
    paint_button(ui, text.into(), if on { Color32::from_rgb(217, 119, 87) } else { Color32::from_white_alpha(32) }, Color32::WHITE, vec2(if wide { ui.available_width() } else { 0.0 }, 20.0), !wide)
}
pub fn paint_button(ui: &mut Ui, text: WidgetText, fill: Color32, ink: Color32, least: Vec2, centred: bool) -> Response {
    let ctx = ui.ctx().clone();
    let room = (ui.available_width() - 16.0).max(10.0);
    let galley = text.into_galley(ui, Some(TextWrapMode::Truncate), room, FontId::proportional(11.5));
    let (rect, r) = ui.allocate_exact_size((galley.size() + vec2(16.0, 4.0)).max(least), Sense::click());
    let hover = fade(&ctx, r.id.with("hover"), r.hovered());
    let press = fade(&ctx, r.id.with("press"), r.is_pointer_button_down_on());
    let fill = tint(&ctx, r.id.with("fill"), fill);
    let rect = rect.expand(0.6 * hover - 1.4 * press);
    let round = rect.height() / 2.0;
    ui.painter().rect_filled(rect, round, fill);
    ui.painter().rect_filled(rect, round, Color32::from_white_alpha((30.0 * hover) as u8));
    let x = if centred { rect.center().x - galley.size().x / 2.0 } else { rect.left() + 9.0 };
    ui.painter().galley_with_override_text_color(pos2(x, rect.center().y - galley.size().y / 2.0), galley, ink);
    r.on_hover_cursor(CursorIcon::PointingHand)
}

/// A colour that changes smoothly.
pub fn tint(ctx: &Context, id: Id, goal: Color32) -> Color32 {
    let [r, g, b, a] = goal.to_array();
    let part = |i: u8, v: u8| follow(ctx, id.with(i), v as f32, 17.0, 0.6).round() as u8;
    Color32::from_rgba_premultiplied(part(0, r), part(1, g), part(2, b), part(3, a))
}

/// A switch with a knob that slides.
pub fn switch(ui: &mut Ui, on: &mut bool, name: &str, usable: bool) -> Response {
    let ctx = ui.ctx().clone();
    let galley = ui.painter().layout_no_wrap(name.into(), FontId::proportional(11.5), Color32::WHITE);
    let (rect, mut r) = ui.allocate_exact_size(vec2(galley.size().x + 31.0, 18.0), if usable { Sense::click() } else { Sense::hover() });
    if usable && r.clicked() {
        *on = !*on;
        r.mark_changed();
    }
    let t = fade(&ctx, r.id.with("on"), *on);
    let hover = fade(&ctx, r.id.with("hover"), usable && r.hovered());
    let clear = 0.4 + 0.6 * fade(&ctx, r.id.with("usable"), usable);
    let track = Rect::from_center_size(pos2(rect.left() + 12.0, rect.center().y), vec2(24.0, 13.0));
    let p = ui.painter();
    let fill = Color32::from_white_alpha(48).lerp_to_gamma(Color32::from_rgb(217, 119, 87), t);
    p.rect_filled(track, 6.5, fill.gamma_multiply(clear));
    let knob = pos2(eframe::egui::lerp(track.left() + 6.5..=track.right() - 6.5, t), track.center().y);
    p.circle(knob, 4.9 + 0.7 * hover, Color32::WHITE.gamma_multiply(clear), Stroke::NONE);
    p.galley(pos2(track.right() + 6.0, rect.center().y - galley.size().y / 2.0), galley, Color32::WHITE);
    r
}

pub fn centred() -> Layout {
    Layout::top_down(Align::Center)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::RawInput;

    fn frames(ctx: &Context, n: usize, mut f: impl FnMut(&mut Ui)) {
        for _ in 0..n {
            ctx.run_ui(RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 400.0))), ..Default::default() }, &mut f).textures_delta.clear();
        }
    }

    #[test]
    fn lengths_glide_and_arrive() {
        let (ctx, id, mut seen) = (Context::default(), Id::unique("a"), vec![]);
        frames(&ctx, 1, |ui| seen.push(glide(ui.ctx(), id, 0.0)));
        frames(&ctx, 60, |ui| seen.push(glide(ui.ctx(), id, 100.0)));
        assert!(seen.windows(2).all(|w| w[1] >= w[0] && w[1] - w[0] < 45.0), "{seen:?}");
        assert!(seen[2] < 60.0 && *seen.last().unwrap() == 100.0);
    }

    #[test]
    fn the_old_one_leaves_before_the_new_one_shows() {
        let (ctx, mut s, mut log) = (Context::default(), Swap::<&str>::default(), vec![]);
        frames(&ctx, 20, |ui| log.push(s.step(ui.ctx(), Some("a"), |a, b| a == b)));
        assert_eq!(*log.last().unwrap(), (Some("a"), 1.0));
        log.clear();
        frames(&ctx, 40, |ui| log.push(s.step(ui.ctx(), Some("b"), |a, b| a == b)));
        let turn = log.iter().position(|l| l.0 == Some("b")).unwrap();
        assert!(turn > 2 && log[turn].1 < 0.1 && log[turn - 1].1 < 0.2 && log.last().unwrap().1 == 1.0);
        frames(&ctx, 20, |ui| log.push(s.step(ui.ctx(), None, |a, b| a == b)));
        assert_eq!(log.last().unwrap().0, None);
    }

    #[test]
    fn cards_unfold_to_the_size_of_their_contents() {
        let (ctx, mut heights) = (Context::default(), vec![]);
        for i in 0..40 {
            let seen = (i as f32 / 10.0).min(1.0);
            frames(&ctx, 1, |ui| {
                let r = reveal(ui, "x", seen, centred(), |ui| ui.allocate_exact_size(vec2(80.0, 50.0), Sense::hover()).0);
                heights.push(if seen > 0.0 { r.height() } else { 0.0 });
            });
        }
        assert!(heights.windows(2).all(|w| w[1] >= w[0] && w[1] - w[0] < 15.0), "{heights:?}");
        assert_eq!(*heights.last().unwrap(), 50.0);
    }
}
