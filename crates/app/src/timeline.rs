//! Which part of a song is on screen: zooming, scrolling and following playback.

use eframe::egui::{Rangef, Rect};

/// Closest zoom, in beats across the screen.
const CLOSEST_BEATS: f64 = 2.0;

#[derive(Clone, Copy, Debug)]
pub struct Timeline {
    /// Where the scroll bar was drawn.
    #[cfg(test)]
    pub bar: Option<Rect>,
    /// 1.0 fits the whole song.
    pub zoom: f64,
    /// Tick at the left edge.
    start: f64,
    end: f64,
    beat: f64,
    last_position: u32,
    /// Whether the playhead was on screen, and so should be kept there.
    following: bool,
}

impl Default for Timeline {
    fn default() -> Self {
        Self {
            #[cfg(test)]
            bar: None,
            zoom: 1.0,
            start: 0.0,
            end: 1.0,
            beat: 24.0,
            last_position: 0,
            following: true,
        }
    }
}

impl Timeline {
    pub fn set_song(&mut self, end: u32, ticks_per_quarter: u16) {
        self.end = f64::from(end.max(1));
        self.beat = f64::from(ticks_per_quarter.max(1));
        self.clamp();
    }

    /// Ticks visible across the screen.
    pub fn span(&self) -> f64 {
        self.end / self.zoom
    }

    pub fn closest(&self) -> f64 {
        (self.end / (self.beat * CLOSEST_BEATS)).max(1.0)
    }

    fn clamp(&mut self) {
        self.zoom = self.zoom.clamp(1.0, self.closest());
        self.start = self.start.clamp(0.0, self.end - self.span());
    }

    /// Zooms while keeping the tick at `anchor` (0.0 left, 1.0 right) in place.
    pub fn zoom_by(&mut self, factor: f64, anchor: f64) {
        let fixed = self.start + self.span() * anchor;
        self.zoom = (self.zoom * factor).clamp(1.0, self.closest());
        self.start = fixed - self.span() * anchor;
        self.moved();
    }

    /// Moves by a fraction of the screen.
    pub fn pan(&mut self, screens: f64) {
        self.start += self.span() * screens;
        self.moved();
    }

    pub fn centre_on(&mut self, tick: f64) {
        self.start = tick - self.span() / 2.0;
        self.moved();
    }

    /// Zooms to show `ticks` from `start`.
    pub fn show_range(&mut self, start: u32, ticks: u32) {
        self.zoom = (self.end / f64::from(ticks.max(1))).clamp(1.0, self.closest());
        self.start = start.into();
        self.moved();
    }

    /// The user moved the view, perhaps away from the playhead.
    fn moved(&mut self) {
        self.clamp();
        self.following = self.shows(self.last_position);
    }

    /// Where on screen a zoom button should zoom: the playhead, or the middle.
    pub fn button_anchor(&self) -> f64 {
        if self.shows(self.last_position) {
            (f64::from(self.last_position) - self.start) / self.span()
        } else {
            0.5
        }
    }

    fn shows(&self, tick: u32) -> bool {
        (self.start..=self.start + self.span()).contains(&f64::from(tick))
    }

    /// Call once per frame after any scrolling. Turns the page when the playhead
    /// leaves the screen, but not if the user has scrolled away from it.
    pub fn follow(&mut self, position: u32) {
        if position != self.last_position && self.following && !self.shows(position) {
            self.start = f64::from(position) - self.span() * 0.05;
            self.clamp();
        }
        self.last_position = position;
        self.following = self.shows(position);
    }

    /// Makes the next move of the playhead bring it into view.
    pub fn resume_following(&mut self) {
        self.following = true;
    }

    pub fn x(&self, lane: Rect, tick: u32) -> f32 {
        lane.left() + ((f64::from(tick) - self.start) / self.span()) as f32 * lane.width()
    }

    pub fn tick(&self, lane: Rect, x: f32) -> u32 {
        let fraction = f64::from((x - lane.left()) / lane.width()).clamp(0.0, 1.0);
        (self.start + self.span() * fraction).min(self.end - 1.0) as u32
    }

    /// First and last tick on screen.
    pub fn visible(&self) -> (u32, u32) {
        (self.start as u32, (self.start + self.span()).ceil() as u32)
    }

    pub fn pixels(&self, lane: Rect, ticks: u32) -> f32 {
        (f64::from(ticks) / self.span()) as f32 * lane.width()
    }

    /// The scroll bar's handle within `track`.
    pub fn handle(&self, track: Rect) -> Rangef {
        let at = |tick: f64| track.left() + (tick / self.end) as f32 * track.width();
        Rangef::new(at(self.start), at(self.start + self.span()))
    }

    /// Scrolls as if the handle's middle were dragged to `x`.
    pub fn scroll_to(&mut self, track: Rect, x: f32) {
        self.centre_on(f64::from((x - track.left()) / track.width()) * self.end);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{pos2, vec2};

    fn timeline() -> (Timeline, Rect) {
        let mut timeline = Timeline::default();
        timeline.set_song(9600, 24);
        (timeline, Rect::from_min_size(pos2(200.0, 0.0), vec2(1000.0, 50.0)))
    }

    #[test]
    fn zooming_keeps_the_pointer_on_the_same_tick() {
        let (mut timeline, lane) = timeline();
        let before = timeline.tick(lane, 700.0);
        timeline.zoom_by(8.0, 0.5);
        assert_eq!(timeline.zoom, 8.0);
        assert!(timeline.tick(lane, 700.0).abs_diff(before) <= 1);
        assert!((timeline.x(lane, before) - 700.0).abs() < 1.0);
        timeline.zoom_by(1e9, 0.5);
        assert_eq!(timeline.span(), 48.0, "stops at two beats");
        timeline.zoom_by(1e-9, 0.2);
        assert_eq!(timeline.visible(), (0, 9600), "zooming right out fits the song");
    }

    #[test]
    fn scrolling_stays_inside_the_song() {
        let (mut timeline, _) = timeline();
        timeline.zoom_by(4.0, 0.0);
        timeline.pan(-5.0);
        assert_eq!(timeline.visible(), (0, 2400));
        timeline.pan(50.0);
        assert_eq!(timeline.visible(), (7200, 9600));
    }

    #[test]
    fn follows_the_playhead_until_the_user_looks_elsewhere() {
        let (mut timeline, _) = timeline();
        timeline.zoom_by(4.0, 0.0);
        timeline.follow(2390);
        timeline.follow(2410);
        assert_eq!(timeline.visible().0, 2290, "turns the page");
        timeline.pan(2.0);
        let looking_at = timeline.visible();
        timeline.follow(2420);
        timeline.follow(2430);
        assert_eq!(timeline.visible(), looking_at, "leaves the user alone");
        timeline.resume_following();
        timeline.follow(0);
        assert_eq!(timeline.visible().0, 0);
    }

    #[test]
    fn very_short_songs_do_not_zoom() {
        let mut timeline = Timeline::default();
        timeline.set_song(1, 24);
        timeline.zoom_by(10.0, 0.5);
        assert_eq!(timeline.zoom, 1.0);
    }
}
