//! Icons drawn as shapes, so they stay crisp at any scale and need no files.

use eframe::egui::{Color32, Painter, Pos2, Shape, Stroke, StrokeKind, Rect, pos2, vec2};
use std::f32::consts::{PI, TAU};

#[derive(Clone, Copy, PartialEq)]
pub enum Icon {
    Play,
    Pause,
    Next,
    Previous,
    Shuffle,
    Repeat,
    RepeatOne,
    Volume(u8),
    Search,
    Settings,
    Refresh,
    Close,
    Note,
    /// Points right when folded, down when open.
    Chevron(bool),
}

/// Draw `icon` centred on `c`, about `s` points large.
pub fn draw(p: &Painter, icon: Icon, c: Pos2, s: f32, color: Color32) {
    let at = |x: f32, y: f32| pos2(c.x + x * s, c.y + y * s);
    let line = Stroke::new((s * 0.095).max(1.4), color);
    let fill = |pts: Vec<Pos2>| {
        p.add(Shape::convex_polygon(pts, color, Stroke::new(s * 0.06, color)));
    };
    let bar = |x0: f32, y0: f32, x1: f32, y1: f32| {
        p.rect_filled(Rect::from_min_max(at(x0, y0), at(x1, y1)), s * 0.05, color);
    };
    let arc = |cx: f32, cy: f32, r: f32, from: f32, to: f32| {
        let pts = (0..=20)
            .map(|i| {
                let a = from + (to - from) * i as f32 / 20.0;
                at(cx + r * a.cos(), cy + r * a.sin())
            })
            .collect();
        p.add(Shape::line(pts, line));
    };
    match icon {
        Icon::Play => fill(vec![at(-0.27, -0.38), at(0.4, 0.0), at(-0.27, 0.38)]),
        Icon::Pause => {
            bar(-0.32, -0.38, -0.08, 0.38);
            bar(0.08, -0.38, 0.32, 0.38);
        }
        Icon::Next => {
            fill(vec![at(-0.38, -0.36), at(0.2, 0.0), at(-0.38, 0.36)]);
            bar(0.24, -0.39, 0.38, 0.39);
        }
        Icon::Previous => {
            fill(vec![at(0.38, -0.36), at(0.38, 0.36), at(-0.2, 0.0)]);
            bar(-0.38, -0.39, -0.24, 0.39);
        }
        Icon::Shuffle => {
            p.add(Shape::line(vec![at(-0.48, -0.25), at(-0.25, -0.25), at(0.15, 0.25), at(0.42, 0.25)], line));
            p.add(Shape::line(vec![at(-0.48, 0.25), at(-0.25, 0.25), at(-0.13, 0.1)], line));
            p.add(Shape::line(vec![at(0.03, -0.1), at(0.15, -0.25), at(0.42, -0.25)], line));
            for y in [-0.25, 0.25] {
                fill(vec![at(0.34, y - 0.15), at(0.52, y), at(0.34, y + 0.15)]);
            }
        }
        Icon::Repeat | Icon::RepeatOne => {
            p.add(Shape::line(vec![at(-0.45, 0.08), at(-0.45, -0.12), at(-0.32, -0.27), at(0.22, -0.27)], line));
            p.add(Shape::line(vec![at(0.45, -0.08), at(0.45, 0.12), at(0.32, 0.27), at(-0.22, 0.27)], line));
            fill(vec![at(0.18, -0.42), at(0.36, -0.27), at(0.18, -0.12)]);
            fill(vec![at(-0.18, 0.12), at(-0.18, 0.42), at(-0.36, 0.27)]);
            if icon == Icon::RepeatOne {
                p.add(Shape::line(vec![at(-0.07, -0.05), at(0.02, -0.12), at(0.02, 0.13)], line));
            }
        }
        Icon::Volume(level) => {
            bar(-0.48, -0.15, -0.28, 0.15);
            fill(vec![at(-0.3, -0.13), at(-0.06, -0.34), at(-0.06, 0.34), at(-0.3, 0.13)]);
            if level == 0 {
                p.line_segment([at(0.12, -0.15), at(0.42, 0.15)], line);
                p.line_segment([at(0.42, -0.15), at(0.12, 0.15)], line);
            }
            if level > 0 {
                arc(-0.02, 0.0, 0.22, -PI / 3.5, PI / 3.5);
            }
            if level > 1 {
                arc(-0.02, 0.0, 0.42, -PI / 3.5, PI / 3.5);
            }
        }
        Icon::Search => {
            p.circle_stroke(at(-0.08, -0.08), s * 0.3, line);
            p.line_segment([at(0.14, 0.14), at(0.4, 0.4)], line);
        }
        Icon::Settings => {
            // Three sliders.
            for (y, knob) in [(-0.3, 0.18), (0.0, -0.18), (0.3, 0.08)] {
                p.line_segment([at(-0.42, y), at(knob - 0.11, y)], line);
                p.line_segment([at(knob + 0.11, y), at(0.42, y)], line);
                p.circle_stroke(at(knob, y), s * 0.11, line);
            }
        }
        Icon::Refresh => {
            arc(0.0, 0.0, 0.36, 0.0, TAU * 0.82);
            fill(vec![at(0.0, -0.36), at(0.24, -0.5), at(0.24, -0.14)].into_iter().map(|p| p + vec2(s * 0.08, s * 0.03)).collect());
        }
        Icon::Close => {
            p.line_segment([at(-0.28, -0.28), at(0.28, 0.28)], line);
            p.line_segment([at(0.28, -0.28), at(-0.28, 0.28)], line);
        }
        Icon::Chevron(open) => {
            let pts = if open { [at(-0.28, -0.14), at(0.0, 0.16), at(0.28, -0.14)] } else { [at(-0.14, -0.28), at(0.16, 0.0), at(-0.14, 0.28)] };
            p.add(Shape::line(pts.to_vec(), line));
        }
        Icon::Note => {
            p.add(Shape::line(vec![at(-0.14, 0.26), at(-0.14, -0.3), at(0.3, -0.38), at(0.3, 0.18)], line));
            p.circle_filled(at(-0.24, 0.27), s * 0.12, color);
            p.circle_filled(at(0.2, 0.19), s * 0.12, color);
        }
    }
}

/// The three bouncing bars next to the playing song.
pub fn equalizer(p: &Painter, c: Pos2, t: Option<f64>, color: Color32) {
    for i in 0..3 {
        let h = match t {
            Some(t) => 4.0 + 8.0 * ((t * (4.1 + i as f64 * 1.3) + i as f64 * 1.9).sin().abs() as f32),
            None => 4.0,
        };
        let x = c.x + (i as f32 - 1.0) * 5.0;
        p.rect_filled(Rect::from_min_size(pos2(x - 1.5, c.y + 6.0 - h), vec2(3.0, h)), 1.0, color);
    }
}

pub fn focus_ring(p: &Painter, r: Rect, color: Color32) {
    p.rect_stroke(r, 6.0, Stroke::new(1.5, color), StrokeKind::Outside);
}
