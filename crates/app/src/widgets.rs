use std::sync::Arc;

use eframe::egui::{
    Align2, Color32, CornerRadius, FontId, Key, Pos2, Rect, Response, Role, Sense, Shape, Stroke, StrokeKind,
    Ui, Vec2, WidgetInfo, pos2, vec2,
};

/// Distinguishable on both light and dark backgrounds.
const TRACK_COLORS: [Color32; 10] = [
    Color32::from_rgb(78, 147, 224),
    Color32::from_rgb(230, 137, 56),
    Color32::from_rgb(76, 170, 108),
    Color32::from_rgb(214, 88, 98),
    Color32::from_rgb(151, 117, 214),
    Color32::from_rgb(186, 148, 40),
    Color32::from_rgb(60, 168, 176),
    Color32::from_rgb(214, 108, 172),
    Color32::from_rgb(132, 158, 58),
    Color32::from_rgb(150, 130, 118),
];

pub fn track_color(track: usize) -> Color32 {
    TRACK_COLORS[track % TRACK_COLORS.len()]
}

pub fn key_name(key: u8) -> String {
    const NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
    format!("{}{}", NAMES[usize::from(key % 12)], i32::from(key / 12) - 1)
}

pub fn clock(seconds: f64) -> String {
    let seconds = seconds.max(0.0) as u64;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

pub fn is_black(key: u8) -> bool {
    matches!(key % 12, 1 | 3 | 6 | 8 | 10)
}

pub struct KeyboardOutput {
    pub response: Response,
    /// Key under the pressed pointer.
    pub pressed: Option<u8>,
}

/// A piano from C1 to C8. `available` keys look playable; `held` ones are lit.
pub fn keyboard(ui: &mut Ui, available: impl Fn(u8) -> bool, held: impl Fn(u8) -> bool) -> KeyboardOutput {
    const LOW: u8 = 24;
    const HIGH: u8 = 108;
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 110.0), Sense::click_and_drag());
    let whites = (LOW..=HIGH).filter(|k| !is_black(*k)).count() as f32;
    let width = rect.width() / whites;
    let black_size = vec2(width * 0.62, rect.height() * 0.62);
    let mut white_rects = Vec::new();
    let mut black_rects = Vec::new();
    let mut x = rect.left();
    for key in LOW..=HIGH {
        if is_black(key) {
            black_rects
                .push((key, Rect::from_min_size(pos2(x - black_size.x / 2.0, rect.top()), black_size)));
        } else {
            white_rects.push((key, Rect::from_min_size(pos2(x, rect.top()), vec2(width, rect.height()))));
            x += width;
        }
    }

    let painter = ui.painter_at(rect);
    let accent = ui.visuals().selection.bg_fill;
    let bottom = CornerRadius { nw: 0, ne: 0, sw: 3, se: 3 };
    for (key, key_rect) in &white_rects {
        let fill = match (held(*key), available(*key)) {
            (true, _) => accent,
            (false, true) => Color32::from_gray(245),
            (false, false) => Color32::from_gray(165),
        };
        painter.rect(*key_rect, bottom, fill, Stroke::new(1.0, Color32::from_gray(90)), StrokeKind::Middle);
        if key % 12 == 0 {
            let at = key_rect.center_bottom() - vec2(0.0, 5.0);
            painter.text(
                at,
                Align2::CENTER_BOTTOM,
                key_name(*key),
                FontId::proportional(10.0),
                Color32::from_gray(70),
            );
        }
    }
    for (key, key_rect) in &black_rects {
        let fill = match (held(*key), available(*key)) {
            (true, _) => accent,
            (false, true) => Color32::from_gray(30),
            (false, false) => Color32::from_gray(100),
        };
        painter.rect(*key_rect, bottom, fill, Stroke::new(1.0, Color32::from_gray(20)), StrokeKind::Middle);
    }

    let pressed =
        response.is_pointer_button_down_on().then(|| response.interact_pointer_pos()).flatten().and_then(
            |at| black_rects.iter().chain(&white_rects).find(|(_, r)| r.contains(at)).map(|(k, _)| *k),
        );
    KeyboardOutput { response, pressed }
}

/// Typing keys laid out like a piano, as semitones above the current octave's C.
pub const TYPING_KEYS: [(Key, u8); 13] = [
    (Key::A, 0),
    (Key::W, 1),
    (Key::S, 2),
    (Key::E, 3),
    (Key::D, 4),
    (Key::F, 5),
    (Key::T, 6),
    (Key::G, 7),
    (Key::Y, 8),
    (Key::H, 9),
    (Key::U, 10),
    (Key::J, 11),
    (Key::K, 12),
];

/// A sample's outline, with its looped part highlighted.
pub fn waveform(ui: &mut Ui, pcm: &Arc<[i16]>, loop_start: Option<u32>) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 130.0), Sense::hover());
    let painter = ui.painter_at(rect);
    let visuals = ui.visuals();
    painter.rect_filled(rect, 4.0, visuals.extreme_bg_color);
    if pcm.is_empty() {
        return response;
    }
    let x_of = |index: usize| rect.left() + rect.width() * index as f32 / pcm.len() as f32;
    let y_of = |value: i16| rect.center().y - f32::from(value) / 32768.0 * (rect.height() / 2.0 - 4.0);
    let accent = track_color(0);
    if let Some(start) = loop_start {
        let looped = Rect::from_min_max(pos2(x_of(start as usize), rect.top()), rect.max);
        painter.rect_filled(looped, 0.0, accent.gamma_multiply(0.15));
        painter.vline(looped.left(), rect.y_range(), Stroke::new(1.0, accent));
        let label = pos2(looped.left() + 5.0, rect.top() + 4.0);
        painter.text(label, Align2::LEFT_TOP, "Loop", FontId::proportional(11.0), accent);
    }
    painter.hline(
        rect.x_range(),
        rect.center().y,
        Stroke::new(1.0, visuals.weak_text_color().gamma_multiply(0.4)),
    );
    let columns = rect.width() as usize;
    if pcm.len() <= columns * 2 {
        let points: Vec<Pos2> = pcm.iter().enumerate().map(|(i, v)| pos2(x_of(i), y_of(*v))).collect();
        painter.add(Shape::line(points, Stroke::new(1.5, accent)));
    } else {
        // More samples than pixels: draw each column's range.
        for column in 0..columns {
            let from = column * pcm.len() / columns;
            let to = ((column + 1) * pcm.len() / columns).max(from + 1);
            let (low, high) =
                pcm[from..to].iter().fold((i16::MAX, i16::MIN), |(low, high), v| (low.min(*v), high.max(*v)));
            let (top, bottom) = (y_of(high), y_of(low).max(y_of(high) + 1.0));
            painter.vline(rect.left() + column as f32, top..=bottom, Stroke::new(1.0, accent));
        }
    }
    response
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Star { filled: bool },
    Play,
    Pause,
    Start,
}

/// A button drawn as shapes, since the bundled font has no such symbols. `name` is
/// its tooltip and what screen readers announce.
pub fn icon_button(ui: &mut Ui, icon: Icon, name: &str, size: Vec2, framed: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let enabled = ui.is_enabled();
    response.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, name));
    let visuals = ui.style().interact(&response);
    let painter = ui.painter();
    if framed {
        painter.rect_filled(rect, visuals.corner_radius, visuals.weak_bg_fill);
    }
    let color = visuals.fg_stroke.color;
    let center = rect.center();
    let r = rect.height().min(rect.width()) * if framed { 0.26 } else { 0.38 };
    match icon {
        Icon::Star { filled } => {
            let points: Vec<Pos2> = (0..10)
                .map(|i| {
                    let angle = std::f32::consts::PI * (i as f32 / 5.0 - 0.5);
                    center + Vec2::angled(angle) * if i % 2 == 0 { r } else { r * 0.45 }
                })
                .collect();
            if filled {
                // A star isn't convex, so fill it as five kites.
                let gold = Color32::from_rgb(226, 170, 40);
                for i in (0..10).step_by(2) {
                    let kite = vec![center, points[(i + 9) % 10], points[i], points[i + 1]];
                    painter.add(Shape::convex_polygon(kite, gold, Stroke::NONE));
                }
            } else {
                painter.add(Shape::closed_line(points, Stroke::new(1.2, color)));
            }
        }
        Icon::Play | Icon::Start => {
            let flip = if icon == Icon::Play { 1.0 } else { -1.0 };
            let triangle = [vec2(-0.7 * flip, -1.0), vec2(1.0 * flip, 0.0), vec2(-0.7 * flip, 1.0)]
                .map(|v| center + v * r);
            painter.add(Shape::convex_polygon(triangle.to_vec(), color, Stroke::NONE));
            if icon == Icon::Start {
                let bar = Rect::from_center_size(center - vec2(r * 1.15, 0.0), vec2(r * 0.35, r * 2.0));
                painter.rect_filled(bar, 0.0, color);
            }
        }
        Icon::Pause => {
            for side in [-0.5, 0.5] {
                let bar = Rect::from_center_size(center + vec2(side * r, 0.0), vec2(r * 0.55, r * 1.9));
                painter.rect_filled(bar, 0.0, color);
            }
        }
    }
    response.on_hover_text(name)
}

/// A thin horizontal level bar.
pub fn meter(ui: &mut Ui, level: f32, color: Color32, width: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(width, 4.0), Sense::hover());
    ui.painter().rect_filled(rect, 2.0, ui.visuals().extreme_bg_color);
    // Square root spreads out the quiet end, closer to how loudness is heard.
    let filled = Rect::from_min_size(rect.min, vec2(width * level.clamp(0.0, 1.0).sqrt(), 4.0));
    ui.painter().rect_filled(filled, 2.0, color);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!([60, 61, 0, 127].map(key_name), ["C4", "C#4", "C-1", "G9"]);
        assert_eq!(clock(125.9), "2:05");
    }
}
