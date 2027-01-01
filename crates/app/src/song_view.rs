//! The selected song: its details, mixer and an overview of every track.

use cartwright_core::{Category, Project, Song, SongId, Track};
use cartwright_engine::Behaviour;
use eframe::egui::{
    self, Align2, Color32, FontId, Rect, RichText, ScrollArea, Sense, Stroke, TextEdit, TextStyle, Ui, pos2,
    vec2,
};

use crate::app::{Action, App, PendingEdit};
use crate::timeline::Timeline;
use crate::widgets::{Icon, clock, icon_button, meter, track_color};

pub const HEADER_WIDTH: f32 = 230.0;
const ROW_HEIGHT: f32 = 52.0;
const CONTROLS_HEIGHT: f32 = 24.0;
const RULER_HEIGHT: f32 = 22.0;
const SCROLL_BAR_HEIGHT: f32 = 18.0;

impl App {
    pub fn show_song(&mut self, ui: &mut Ui) {
        let position = self.position();
        let Some(document) = &self.document else { return };
        let Some((id, song)) = self.song.and_then(|id| Some((id, document.project.songs.get(&id)?))) else {
            ui.centered_and_justified(|ui| ui.weak("Choose a song on the left."));
            return;
        };

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let star = Icon::Star { filled: song.favourite };
            if icon_button(ui, star, "Favourite", vec2(24.0, 24.0), false).clicked() {
                self.actions.push(Action::ToggleFavourite(id));
            }
            let mut name = song.name.clone();
            let edit = TextEdit::singleline(&mut name).font(TextStyle::Heading).desired_width(360.0);
            if ui.add(edit).on_hover_text("Click to rename").changed() {
                self.edits.push(edit_song(id, "Rename song", move |song| song.name = name).joined());
            }
            let mut category = song.category;
            egui::ComboBox::from_id_salt("category")
                .selected_text(match category {
                    Category::Music => "Music",
                    Category::SoundEffect => "Sound effect",
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut category, Category::Music, "Music");
                    ui.selectable_value(&mut category, Category::SoundEffect, "Sound effect");
                });
            if category != song.category {
                self.edits.push(edit_song(id, "Change category", move |song| song.category = category));
            }
        });
        if song.tracks.is_empty() {
            ui.add_space(8.0);
            ui.weak("This song has no tracks.");
            if ui.button("Add track").clicked() {
                self.actions.push(Action::AddTrack);
            }
            return;
        }
        let limits = document.console_limits(id);
        ui.horizontal_wrapped(|ui| show_details(ui, &document.project, id, song, &limits, &mut self.edits));
        ui.add_space(4.0);

        self.timeline.set_song(song.end().max(1), song.ticks_per_quarter);
        if !self.editor.dragging() {
            self.timeline.follow(position);
        }
        egui::Panel::bottom("scroll bar")
            .resizable(false)
            .exact_size(SCROLL_BAR_HEIGHT)
            .frame(egui::Frame::NONE)
            .show_separator_line(false)
            .show(ui, |ui| show_scroll_bar(ui, &mut self.timeline));
        if self.editor.open {
            egui::Panel::bottom("piano roll")
                .resizable(true)
                .default_size(390.0)
                .size_range(240.0..=(ui.available_height() - 110.0).max(241.0))
                .frame(egui::Frame::NONE)
                .show(ui, |ui| self.show_piano_roll(ui));
        }
        self.show_tracks(ui);
    }

    fn show_tracks(&mut self, ui: &mut Ui) {
        let Some(document) = &self.document else { return };
        let Some(song) = self.song.and_then(|id| document.project.songs.get(&id)) else { return };
        let silenced = self.silenced();
        let end = song.end().max(1);
        let tick = self.player.as_ref().map_or(0, |p| p.tick());

        let area = ui.available_rect_before_wrap();
        zoom_and_scroll(ui, &mut self.timeline, lane_of(area));
        let size = vec2(ui.available_width(), CONTROLS_HEIGHT);
        let (row, _) = ui.allocate_exact_size(size, Sense::hover());
        show_zoom_controls(ui, &mut self.timeline, row);
        let size = vec2(ui.available_width(), RULER_HEIGHT);
        let (row, _) = ui.allocate_exact_size(size, Sense::hover());
        let timeline = self.timeline;
        draw_ruler(ui, song, lane_of(row), &timeline, end);
        let mut seek = seek_response(ui, lane_of(row), "ruler", &timeline);

        ScrollArea::vertical().id_salt("tracks").auto_shrink(false).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            for (index, track) in song.tracks.iter().enumerate() {
                let size = vec2(ui.available_width(), ROW_HEIGHT);
                let (row, _) = ui.allocate_exact_size(size, Sense::hover());
                if !ui.is_rect_visible(row) {
                    continue;
                }
                let position = track.position(tick);
                let audible = silenced >> (index % 32) & 1 == 0;
                let color = track_color(index);

                let header = Rect::from_min_size(row.min, vec2(HEADER_WIDTH - 8.0, ROW_HEIGHT));
                let builder = egui::UiBuilder::new().max_rect(header.shrink2(vec2(4.0, 3.0))).id_salt(index);
                ui.scope_builder(builder, |ui| {
                    ui.horizontal(|ui| {
                        let bit = 1u32 << (index % 32);
                        for (letter, hint, mask, on) in [
                            ("M", "Mute", &mut self.muted, Color32::from_rgb(196, 70, 70)),
                            ("S", "Solo", &mut self.soloed, Color32::from_rgb(176, 134, 20)),
                        ] {
                            let active = *mask & bit != 0;
                            let text = RichText::new(letter).small().strong();
                            let text = if active { text.color(Color32::WHITE) } else { text };
                            let mut button = egui::Button::new(text).min_size(vec2(20.0, 18.0));
                            if active {
                                button = button.fill(on);
                            }
                            let hint = format!("{hint} {}", track.name);
                            if ui.add(button).on_hover_text(hint).clicked() {
                                *mask ^= bit;
                                self.actions.push(Action::UpdateMutes);
                            }
                        }
                        let edited = self.editor.open && self.editor.track == index;
                        let name = RichText::new(&track.name).strong();
                        let button = ui.add(egui::Button::selectable(edited, name).truncate());
                        if button.clicked() {
                            self.actions.push(Action::EditTrack(index));
                        }
                        button.context_menu(|ui| {
                            for (name, action) in [
                                ("Edit notes", Action::EditTrack(index)),
                                ("Make a copy", Action::CopyTrack(index)),
                                ("Delete", Action::DeleteTrack(index)),
                            ] {
                                if ui.button(name).clicked() {
                                    self.actions.push(action);
                                }
                            }
                        });
                        button.on_hover_text("Click to edit this track's notes");
                    });
                    ui.add(
                        egui::Label::new(
                            RichText::new(playing(&document.project, track, position)).weak().size(11.5),
                        )
                        .truncate(),
                    );
                    let level = self.player.as_ref().map_or(0.0, |p| p.level(index));
                    meter(ui, level, color, HEADER_WIDTH - 24.0);
                });

                let lane = lane_of(row);
                let color = if audible { color } else { ui.visuals().weak_text_color().gamma_multiply(0.5) };
                draw_track(ui, song, track, lane, &timeline, color, position);
                seek = seek.or(seek_response(ui, lane, index, &timeline));
            }
            ui.add_space(4.0);
            if ui.button("Add track").clicked() {
                self.actions.push(Action::AddTrack);
            }
            if let Some(tick) = seek {
                self.actions.push(Action::Seek(tick));
            }
        });
    }
}

fn edit_song(id: SongId, label: &'static str, edit: impl FnOnce(&mut Song) + 'static) -> PendingEdit {
    PendingEdit::new(id, label, move |song| {
        edit(song);
        None
    })
}

/// A number to drag or type. Reports the new value only once the user is done, since
/// some changes restart playback.
fn number(
    ui: &mut Ui,
    name: &'static str,
    value: f64,
    tolerance: f64,
    style: impl FnOnce(egui::DragValue<'static>) -> egui::DragValue<'static>,
) -> Option<f64> {
    let id = ui.scope_id().with(name);
    let before: f64 = ui.data(|d| d.get_temp(id)).unwrap_or(value);
    // The widget reports through a cell so that it can be styled by the caller.
    let changed = std::rc::Rc::new(std::cell::Cell::new(None));
    let report = changed.clone();
    let drag = egui::DragValue::from_get_set(move |new| {
        if new.is_some() {
            report.set(new);
        }
        report.get().unwrap_or(before)
    });
    let response = ui.add(style(drag));
    let now = changed.get().unwrap_or(before);
    if response.dragged() || response.has_focus() {
        ui.data_mut(|d| d.insert_temp(id, now));
        return None;
    }
    ui.data_mut(|d| d.remove::<f64>(id));
    // Typing a rounded number back in is not a change.
    ((now - value).abs() > tolerance).then_some(now)
}

/// Tempo, length, loop and reverb, all editable in place.
fn show_details(
    ui: &mut Ui,
    project: &Project,
    id: SongId,
    song: &Song,
    limits: &[String],
    edits: &mut Vec<PendingEdit>,
) {
    let bar = f64::from(song.ticks_per_quarter.max(1)) * 4.0;
    let end = song.end().max(1);
    ui.weak(format!("{}  ·  {} notes", clock(song.duration()), song.note_count()));

    ui.add_space(6.0);
    ui.weak("Tempo");
    if let [only] = song.tempo.as_slice() {
        let style =
            |d: egui::DragValue<'static>| d.range(20.0..=300.0).speed(0.5).max_decimals(1).suffix(" BPM");
        if let Some(bpm) = number(ui, "tempo", only.bpm, 0.051, style) {
            edits.push(edit_song(id, "Change tempo", move |song| song.tempo[0].bpm = bpm));
        }
    } else {
        let tempo = song.tempo.iter().map(|t| t.bpm);
        let (slowest, fastest) = (tempo.clone().fold(f64::MAX, f64::min), tempo.fold(0.0, f64::max));
        ui.label(format!("{slowest:.0} to {fastest:.0} BPM"))
            .on_hover_text("This song changes tempo. Edit it in the piano roll's Tempo lane");
    }

    ui.add_space(6.0);
    ui.weak("Length");
    let style =
        |d: egui::DragValue<'static>| d.range(0.25..=2000.0).speed(0.05).max_decimals(2).suffix(" bars");
    // One length for all would flatten loops that differ between tracks.
    let shared = song.common_loop().is_some();
    let bars = ui.add_enabled_ui(shared, |ui| number(ui, "length", f64::from(end) / bar, 0.0051, style));
    if !shared {
        bars.response
            .on_hover_text("These tracks have their own loops. Match them first to change the length");
    }
    if let Some(bars) = bars.inner {
        edits.push(edit_song(id, "Change length", move |song| song.set_length((bars * bar).round() as u32)));
    }

    ui.add_space(6.0);
    match song.common_loop() {
        Some(range) => {
            let mut loops = range.is_some();
            if ui.checkbox(&mut loops, "Loop").changed() {
                let start = loops.then_some(0);
                edits.push(edit_song(id, "Change loop", move |song| song.set_loop(start)));
            }
            if let Some(range) = range {
                ui.weak("from bar");
                let last = f64::from(end) / bar + 1.0;
                let style =
                    move |d: egui::DragValue<'static>| d.range(1.0..=last).speed(0.05).max_decimals(2);
                if let Some(from) = number(ui, "loop", f64::from(range.start) / bar + 1.0, 0.0051, style) {
                    let start = ((from - 1.0) * bar).round() as u32;
                    edits.push(edit_song(id, "Change loop", move |song| song.set_loop(Some(start))));
                }
            }
        }
        None => {
            ui.label("Tracks loop separately");
            let longest = song.tracks.iter().max_by_key(|t| t.end).and_then(|t| t.loop_range);
            let hint = "Make every track loop over the same part as the longest one";
            if ui.small_button("Match").on_hover_text(hint).clicked() {
                let start = longest.map(|range| range.start);
                edits.push(edit_song(id, "Change loop", move |song| song.set_loop(start)));
            }
        }
    }

    ui.add_space(6.0);
    let behaviour = Behaviour::of(&project.driver);
    let style = |d: egui::DragValue<'static>| d.range(0..=127).max_decimals(0);
    if behaviour.reverb {
        ui.weak("Reverb");
        let reverb = song.reverb.unwrap_or(project.driver.default_reverb);
        if let Some(reverb) = number(ui, "reverb", reverb.into(), 0.5, style) {
            edits.push(edit_song(id, "Change reverb", move |song| song.reverb = Some(reverb as u8)));
        }
    }
    if behaviour.song_volume {
        ui.weak("Volume");
        if let Some(volume) = number(ui, "volume", song.volume.into(), 0.5, style) {
            edits.push(edit_song(id, "Change song volume", move |song| song.volume = volume as u8));
        }
    }

    if !limits.is_empty() {
        ui.add_space(6.0);
        let text = RichText::new("Over console limits").color(ui.visuals().warn_fg_color);
        ui.label(text).on_hover_text(format!(
            "{}.\n\nThe console drops notes it has no room for, which many games rely on. \
             Clean sound has no such limits for sampled notes.",
            limits.join(".\n")
        ));
    }
}

fn lane_of(row: Rect) -> Rect {
    Rect::from_min_max(pos2(row.left() + HEADER_WIDTH, row.top()), row.max)
}

/// The instrument in use at a position.
fn playing(project: &Project, track: &Track, position: u32) -> String {
    let current = track.programs.iter().rfind(|p| p.tick <= position).or(track.programs.first());
    match current {
        Some(change) => match change.instrument.and_then(|id| project.instruments.get(&id)) {
            Some(instrument) => instrument.name.clone(),
            None => format!("Unreadable instrument {}", change.program),
        },
        None => "No instrument".into(),
    }
}

fn show_zoom_controls(ui: &mut Ui, timeline: &mut Timeline, row: Rect) {
    let buttons = Rect::from_min_size(row.min, vec2(HEADER_WIDTH - 8.0, row.height()));
    let builder = egui::UiBuilder::new().max_rect(buttons.shrink2(vec2(4.0, 0.0))).id_salt("zoom");
    ui.scope_builder(builder, |ui| {
        ui.horizontal(|ui| {
            ui.weak("Zoom");
            let anchor = timeline.button_anchor();
            let out = egui::Button::new("-").min_size(vec2(22.0, 0.0));
            if ui.add_enabled(timeline.zoom > 1.0, out).on_hover_text("Zoom out").clicked() {
                timeline.zoom_by(1.0 / 1.5, anchor);
            }
            let closer = egui::Button::new("+").min_size(vec2(22.0, 0.0));
            if ui.add_enabled(timeline.zoom < timeline.closest(), closer).on_hover_text("Zoom in").clicked() {
                timeline.zoom_by(1.5, anchor);
            }
            let fit = egui::Button::new("Fit");
            if ui.add_enabled(timeline.zoom > 1.0, fit).on_hover_text("Show the whole song").clicked() {
                timeline.zoom_by(0.0, 0.0);
            }
        });
    });

    let lane = lane_of(row);
    if timeline.zoom <= 1.0 {
        let hint = "Ctrl+scroll to zoom in. Click a track's name to edit its notes.";
        let color = ui.visuals().weak_text_color();
        ui.painter().text(lane.left_center(), Align2::LEFT_CENTER, hint, FontId::proportional(11.5), color);
    }
}

/// For the tracks and the piano roll alike. Always there, and full when the whole song
/// is on screen.
fn show_scroll_bar(ui: &mut Ui, timeline: &mut Timeline) {
    let area = ui.available_rect_before_wrap();
    let lane = lane_of(area);
    // The ordinary wheel has nothing else to do here.
    let wheel = ui.input(|i| i.smooth_scroll_delta().y);
    if wheel != 0.0 && ui.rect_contains_pointer(area) {
        timeline.pan(f64::from(-wheel / lane.width()));
        ui.ctx().request_repaint();
    }
    zoom_and_scroll(ui, timeline, lane);
    let track = Rect::from_center_size(lane.center(), vec2(lane.width(), 12.0));
    #[cfg(test)]
    {
        timeline.bar = Some(track);
    }
    let response = ui.interact(track, ui.scope_id().with("scroll bar"), Sense::click_and_drag());
    let response = if timeline.zoom <= 1.0 {
        response.on_hover_text("The whole song is on screen. Zoom in to scroll.")
    } else {
        response
    };
    if let Some(pointer) = response.interact_pointer_pos() {
        let handle = timeline.handle(track);
        if response.dragged() && !response.drag_started() {
            timeline.scroll_to(track, handle.center() + response.drag_delta().x);
        } else if !handle.contains(pointer.x) {
            timeline.scroll_to(track, pointer.x);
        }
    }
    let handle = timeline.handle(track);
    // Keep the handle easy to grab however far in the view is.
    let width = handle.span().max(24.0);
    let left = handle.center() - width / 2.0;
    let left = left.clamp(track.left(), track.right() - width);
    ui.painter().rect_filled(track, 5.0, ui.visuals().extreme_bg_color);
    let fill = ui.style().interact(&response).bg_fill;
    let handle = Rect::from_x_y_ranges(left..=left + width, track.y_range());
    ui.painter().rect_filled(handle, 5.0, fill);
}

/// Ctrl+scroll or pinch to zoom at the pointer. To move: a sideways wheel, a swipe or
/// Shift+scroll, also over the names beside the lanes.
pub fn zoom_and_scroll(ui: &Ui, timeline: &mut Timeline, lanes: Rect) {
    if !ui.rect_contains_pointer(lanes.with_min_x(lanes.left() - HEADER_WIDTH)) {
        return;
    }
    let (zoom, scroll, pointer) =
        ui.input(|i| (i.zoom_delta(), i.smooth_scroll_delta().x, i.pointer.hover_pos()));
    if let Some(pointer) = pointer
        && zoom != 1.0
        && pointer.x >= lanes.left()
    {
        timeline.zoom_by(zoom.into(), f64::from((pointer.x - lanes.left()) / lanes.width()));
    }
    if scroll != 0.0 {
        timeline.pan(f64::from(-scroll / lanes.width()));
        // The scroll bar is already drawn by now.
        ui.ctx().request_repaint();
    }
}

/// Click or drag to choose a position; reported on release.
pub fn seek_response(ui: &Ui, lane: Rect, salt: impl egui::AsIdSalt, timeline: &Timeline) -> Option<u32> {
    let response = ui.interact(lane, ui.scope_id().with(salt), Sense::click_and_drag());
    let pointer = response.hover_pos().or(response.interact_pointer_pos())?;
    let x = pointer.x.clamp(lane.left(), lane.right());
    let stroke = Stroke::new(1.0, ui.visuals().text_color().gamma_multiply(0.35));
    ui.painter().vline(x, lane.y_range(), stroke);
    let chosen = response.clicked() || response.drag_stopped_by(egui::PointerButton::Primary);
    chosen.then(|| timeline.tick(lane, x))
}

/// Ticks of every `step` on screen.
pub fn marks(timeline: &Timeline, step: u32, end: u32) -> impl Iterator<Item = u32> {
    let (first, last) = timeline.visible();
    (first / step..=last / step).map(move |i| i * step).filter(move |tick| *tick < end)
}

pub fn draw_ruler(ui: &Ui, song: &Song, lane: Rect, timeline: &Timeline, end: u32) {
    let painter = ui.painter_at(lane);
    let color = ui.visuals().weak_text_color();
    let beat = u32::from(song.ticks_per_quarter.max(1));
    let bar = beat * 4;
    let label = |tick: u32, text: String| {
        let at = pos2(timeline.x(lane, tick) + 3.0, lane.bottom() - 2.0);
        painter.text(at, Align2::LEFT_BOTTOM, text, FontId::proportional(11.0), color);
    };
    if timeline.pixels(lane, beat) >= 14.0 {
        for tick in marks(timeline, beat, end) {
            painter.vline(
                timeline.x(lane, tick),
                lane.bottom() - 3.0..=lane.bottom(),
                Stroke::new(1.0, color),
            );
            if timeline.pixels(lane, beat) >= 45.0 && !tick.is_multiple_of(bar) {
                label(tick, format!("{}.{}", tick / bar + 1, tick % bar / beat + 1));
            }
        }
    }
    // Number every 1, 2, 4... bars so labels never collide.
    let mut every = 1;
    while timeline.pixels(lane, bar * every) < 45.0 {
        every *= 2;
    }
    for tick in marks(timeline, bar * every, end) {
        painter.vline(timeline.x(lane, tick), lane.bottom() - 6.0..=lane.bottom(), Stroke::new(1.0, color));
        label(tick, (tick / bar + 1).to_string());
    }
}

/// Bar lines, and beat lines once there's room for them.
pub fn draw_grid(ui: &Ui, song: &Song, lane: Rect, timeline: &Timeline, end: u32) {
    let painter = ui.painter_at(lane);
    let beat = u32::from(song.ticks_per_quarter.max(1));
    let color = ui.visuals().weak_text_color();
    for (step, strength) in [(beat, 0.12), (beat * 4, 0.3)] {
        if timeline.pixels(lane, step) >= 24.0 {
            for tick in marks(timeline, step, end) {
                let stroke = Stroke::new(1.0, color.gamma_multiply(strength));
                painter.vline(timeline.x(lane, tick), lane.y_range(), stroke);
            }
        }
    }
}

fn draw_track(
    ui: &Ui,
    song: &Song,
    track: &Track,
    lane: Rect,
    timeline: &Timeline,
    color: Color32,
    position: u32,
) {
    let painter = ui.painter_at(lane);
    painter.rect_filled(lane, 3.0, ui.visuals().extreme_bg_color);
    if let Some(range) = track.loop_range {
        let left = timeline.x(lane, range.start);
        let looped = Rect::from_x_y_ranges(left..=timeline.x(lane, range.end), lane.y_range());
        painter.rect_filled(looped, 0.0, color.gamma_multiply(0.08));
        painter.vline(left, lane.y_range(), Stroke::new(1.0, color.gamma_multiply(0.5)));
    }
    draw_grid(ui, song, lane, timeline, song.end());
    let low = track.notes.iter().map(|n| n.key).min().unwrap_or(60);
    let high = track.notes.iter().map(|n| n.key).max().unwrap_or(60);
    // At least an octave, so a one-note track isn't drawn as a solid block.
    let span = f32::from(high - low).max(12.0) + 1.0;
    let middle = f32::from(low) + f32::from(high - low) / 2.0;
    let inner = lane.shrink2(vec2(0.0, 4.0));
    let height = (inner.height() / span).max(2.0);
    let (first, last) = timeline.visible();
    for note in track.notes.iter().filter(|n| n.start <= last && n.start + n.length >= first) {
        let y = inner.center().y - (f32::from(note.key) - middle) / span * inner.height();
        let left = timeline.x(lane, note.start);
        let right = timeline.x(lane, note.start + note.length).max(left + 1.5);
        let sounding = (note.start..note.start + note.length).contains(&position) && position > 0;
        let strength = 0.45 + 0.55 * f32::from(note.velocity) / 127.0;
        let fill = if sounding { ui.visuals().strong_text_color() } else { color.gamma_multiply(strength) };
        painter.rect_filled(
            Rect::from_x_y_ranges(left..=right, y - height / 2.0..=y + height / 2.0),
            1.0,
            fill,
        );
    }
    let playhead = Stroke::new(1.5, ui.visuals().strong_text_color());
    painter.vline(timeline.x(lane, position), lane.y_range(), playhead);
}
