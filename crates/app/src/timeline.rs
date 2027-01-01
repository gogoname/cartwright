//! Where a song's ticks fall on screen. The whole song always fits.

use eframe::egui::Rect;

#[derive(Clone, Copy, Debug)]
pub struct Timeline {
    end: f64,
}

impl Timeline {
    pub fn new(end: u32) -> Self {
        Self { end: f64::from(end.max(1)) }
    }

    pub fn x(&self, lane: Rect, tick: u32) -> f32 {
        lane.left() + (f64::from(tick) / self.end) as f32 * lane.width()
    }

    pub fn tick(&self, lane: Rect, x: f32) -> u32 {
        let fraction = f64::from((x - lane.left()) / lane.width()).clamp(0.0, 1.0);
        (self.end * fraction).min(self.end - 1.0) as u32
    }

    pub fn pixels(&self, lane: Rect, ticks: u32) -> f32 {
        (f64::from(ticks) / self.end) as f32 * lane.width()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{pos2, vec2};

    #[test]
    fn positions_match_ticks() {
        let timeline = Timeline::new(1000);
        let lane = Rect::from_min_size(pos2(200.0, 0.0), vec2(500.0, 50.0));
        assert_eq!(timeline.x(lane, 500), 450.0);
        assert_eq!(timeline.tick(lane, 450.0), 500);
        assert_eq!(timeline.tick(lane, 9999.0), 999, "stays inside the song");
        assert_eq!(timeline.pixels(lane, 100), 50.0);
    }
}
