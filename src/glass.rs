//! Liquid glass: a clear bubble that bends what is behind its edges, with a bright rim.

use eframe::egui::epaint::{Mesh, Vertex, WHITE_UV};
use eframe::egui::{Color32, Frame, Margin, Painter, Pos2, Rect, Shape, TextureId, Ui, Vec2, layers::ShapeIdx, vec2};
use std::sync::Arc;

/// How far in from the edge the glass bends the picture, and by how much, in points.
const BEZEL: f32 = 11.0;
const BEND: f32 = 15.0;
/// White text stays readable on anything darker than this, out of 255.
const READABLE: f32 = 92.0;

/// How bright the picture behind the window is, point by point.
#[derive(Default)]
pub struct Light {
    pub width: usize,
    pub height: usize,
    pub level: Vec<u8>,
}

#[derive(Clone, Default)]
pub struct Glass {
    pub picture: Option<TextureId>,
    /// The area the picture covers, in points.
    pub covers: Vec2,
    pub light: Arc<Light>,
}

/// A rounded rectangle `depth` inside `rect`: each point with the direction that faces outwards.
/// It has the same number of points at every depth, so two of them can be joined.
fn outline(rect: Rect, radius: f32, depth: f32) -> Vec<(Pos2, Vec2)> {
    const STEPS: usize = 10;
    let radius = radius.min(rect.width() / 2.0).min(rect.height() / 2.0);
    let core = rect.shrink(radius);
    let mut out = Vec::with_capacity(4 * (STEPS + 1));
    let corners = [core.right_bottom(), core.left_bottom(), core.left_top(), core.right_top()];
    for (i, c) in corners.into_iter().enumerate() {
        for s in 0..=STEPS {
            let n = Vec2::angled((i as f32 + s as f32 / STEPS as f32) * std::f32::consts::FRAC_PI_2);
            // Deeper than the corner is round, the corner stays sharp and moves in.
            let sharp = vec2(n.x.signum(), n.y.signum()) * (depth - radius).max(0.0);
            let sharp = if i % 2 == 0 { vec2(sharp.x.abs(), sharp.y.abs()) * if i == 0 { 1.0 } else { -1.0 } } else { vec2(sharp.x.abs(), -sharp.y.abs()) * if i == 1 { -1.0 } else { 1.0 } };
            out.push((c + n * (radius - depth).max(0.0) - sharp, n));
        }
    }
    out
}

/// Joins rings of points into one surface. Each ring is a depth, and `paint` gives the look of a point.
fn rings(mesh: &mut Mesh, rect: Rect, radius: f32, depths: &[f32], fill: bool, paint: impl Fn(usize, Pos2, Vec2) -> (Pos2, Color32)) {
    let start = mesh.vertices.len() as u32;
    let mut n = 0;
    for (i, d) in depths.iter().enumerate() {
        let ring = outline(rect, radius, *d);
        n = ring.len() as u32;
        for (pos, out) in ring {
            let (uv, color) = paint(i, pos, out);
            mesh.vertices.push(Vertex { pos, uv, color });
        }
    }
    for ring in 0..depths.len() as u32 - 1 {
        for k in 0..n {
            let (a, b) = (start + ring * n + k, start + ring * n + (k + 1) % n);
            mesh.add_triangle(a, b, a + n);
            mesh.add_triangle(b, b + n, a + n);
        }
    }
    if fill {
        let last = start + (depths.len() as u32 - 1) * n;
        for k in 1..n - 1 {
            mesh.add_triangle(last, last + k, last + k + 1);
        }
    }
}

impl Glass {
    /// The brightness behind `rect`, leaning towards its bright parts.
    fn brightness(&self, rect: Rect) -> f32 {
        let l = &*self.light;
        if l.level.is_empty() {
            return 128.0;
        }
        let cell = |v: f32, of: f32, n: usize| ((v / of * n as f32).max(0.0) as usize).min(n - 1);
        let (x0, x1) = (cell(rect.left(), self.covers.x, l.width), cell(rect.right(), self.covers.x, l.width));
        let (y0, y1) = (cell(rect.top(), self.covers.y, l.height), cell(rect.bottom(), self.covers.y, l.height));
        let mut all: Vec<u8> = (y0..=y1).flat_map(|y| l.level[y * l.width + x0..=y * l.width + x1].iter().copied()).collect();
        all.sort_unstable();
        all[all.len() * 9 / 10] as f32
    }

    pub fn paint(&self, painter: &Painter, at: ShapeIdx, rect: Rect, radius: u8, tint: Color32) {
        self.faded(painter, at, rect, radius, tint, 1.0);
    }

    /// The same, but see-through: `seen` goes from 0 to 1.
    pub fn faded(&self, painter: &Painter, at: ShapeIdx, rect: Rect, radius: u8, tint: Color32, seen: f32) {
        let radius = radius as f32;
        let mut shapes = vec![];
        // Stop short of the middle, where both sides would meet.
        let bezel = BEZEL.min(rect.width().min(rect.height()) / 2.0 - 1.0).max(1.0);

        if let Some(id) = self.picture {
            let mut lens = Mesh::with_texture(id);
            let depths: Vec<f32> = [-0.5, 0.5].into_iter().chain((1..=7).map(|i| 0.5 + (bezel - 0.5) * i as f32 / 7.0)).collect();
            let solid = Color32::WHITE.gamma_multiply(seen);
            rings(&mut lens, rect, radius, &depths, true, |i, pos, out| {
                // Like the round edge of a drop: strongest at the rim, nothing further in.
                let t = 1.0 - (depths[i].max(0.0) / bezel).min(1.0);
                let from = pos - out * BEND * (bezel / BEZEL) * t * t;
                ((from.to_vec2() / self.covers).to_pos2(), if i == 0 { Color32::TRANSPARENT } else { solid })
            });
            shapes.push(Shape::mesh(lens));
        }

        // Clear on dark backgrounds, and just dark enough on bright ones to read white text.
        let light = self.brightness(rect);
        let dark = (1.0 - READABLE / light.max(1.0)).clamp(0.16, 0.66);
        let [r, g, b, _] = tint.to_array();
        shapes.push(Shape::rect_filled(rect, radius, Color32::from_rgba_unmultiplied(r, g, b, (dark * 255.0 * seen) as u8)));

        // Light inside the edge, then the rim: brightest where light from the top left enters and leaves.
        let mut shine = Mesh::default();
        let white = |a: f32| Color32::from_white_alpha((a * seen) as u8);
        rings(&mut shine, rect, radius, &[0.5, bezel * 0.35, bezel * 0.8], false, |i, _, out| {
            let top = 0.5 - out.y * 0.5;
            (WHITE_UV, white([26.0 + 22.0 * top, 9.0, 0.0][i]))
        });
        rings(&mut shine, rect, radius, &[-0.2, 0.6, 1.6], false, |i, _, out| {
            let facing = out.dot(vec2(-0.55, -0.835)).abs().powi(2);
            (WHITE_UV, if i == 1 { white(20.0 + 135.0 * facing) } else { Color32::TRANSPARENT })
        });
        shapes.push(Shape::mesh(shine));
        painter.set(at, Shape::Vec(shapes));
    }

    /// A bubble that unfolds as `seen` goes from 0 to 1, and grows and shrinks with its contents.
    #[allow(clippy::too_many_arguments)]
    pub fn card(&self, ui: &mut Ui, id: &str, tint: Color32, radius: u8, margin: Margin, seen: f32, add: impl FnOnce(&mut Ui)) {
        let at = ui.painter().add(Shape::Noop);
        let r = crate::motion::reveal(ui, id, seen, crate::motion::centred(), |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            Frame::new().inner_margin(margin).show(ui, add).response.rect
        });
        if r.width() > 6.0 && r.height() > 6.0 {
            self.faded(ui.painter(), at, r, radius, tint, seen);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::pos2;

    #[test]
    fn outlines_stay_inside_and_shrink() {
        let rect = Rect::from_min_size(pos2(10.0, 20.0), vec2(200.0, 40.0));
        for depth in [0.0, 5.0, 12.0, 19.0] {
            let inner = rect.shrink(depth).expand(0.01);
            let o = outline(rect, 14.0, depth);
            assert_eq!(o.len(), 44);
            assert!(o.iter().all(|(p, _)| inner.contains(*p)), "{depth}");
            // It reaches all four sides.
            let mut b = Rect::NOTHING;
            o.iter().for_each(|(p, _)| b.extend_with(*p));
            assert!((b.width() - inner.width()).abs() < 0.1 && (b.height() - inner.height()).abs() < 0.1, "{depth} {b:?}");
        }
    }

    #[test]
    fn brightness_looks_only_behind_the_bubble() {
        let light = Light { width: 4, height: 1, level: vec![10, 10, 240, 240] };
        let g = Glass { picture: None, covers: vec2(40.0, 10.0), light: Arc::new(light) };
        assert_eq!(g.brightness(Rect::from_min_max(pos2(0.0, 0.0), pos2(19.0, 10.0))), 10.0);
        assert_eq!(g.brightness(Rect::from_min_max(pos2(21.0, 0.0), pos2(90.0, 10.0))), 240.0);
        assert_eq!(Glass::default().brightness(Rect::ZERO), 128.0);
    }
}
