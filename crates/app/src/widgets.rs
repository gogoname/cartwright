use eframe::egui::{
    Color32, Pos2, Rect, Response, Role, Sense, Shape, Stroke, Ui, Vec2, WidgetInfo, pos2, vec2,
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

pub fn clock(seconds: f64) -> String {
    let seconds = seconds.max(0.0) as u64;
    format!("{}:{:02}", seconds / 60, seconds % 60)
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
    fn clock_shows_minutes_and_seconds() {
        assert_eq!(clock(125.9), "2:05");
    }
}
