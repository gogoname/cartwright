//! The note editor for one track, with a lane below for velocity, tempo and settings.

use std::collections::BTreeMap;

use cartwright_core::{
    InstrumentId, Note, Param, Project, Selection, Song, SongId, Track, notes_from_text, notes_to_text,
};
use eframe::egui::{
    self, Align2, Color32, CursorIcon, Event, FontId, Key, Modifiers, Popup, PopupCloseBehavior, Pos2, Rect,
    RichText, ScrollArea, Sense, Shape, Stroke, StrokeKind, TextEdit, Ui, ViewportCommand, pos2, vec2,
};

use crate::app::{App, PendingEdit};
use crate::song_view::{HEADER_WIDTH, draw_grid, draw_ruler, seek_response, zoom_and_scroll};
use crate::timeline::Timeline;
use crate::widgets::{is_black, key_name, track_color};

const KEYS_WIDTH: f32 = 46.0;
const RULER_HEIGHT: f32 = 20.0;
const LANE_HEIGHT: f32 = 84.0;
const SLOWEST: f64 = 20.0;
const FASTEST: f64 = 300.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tool {
    Draw,
    Select,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lane {
    Velocity,
    Tempo,
    Param(Param),
}

impl Lane {
    fn name(self) -> &'static str {
        match self {
            Lane::Velocity => "Velocity",
            Lane::Tempo => "Tempo",
            Lane::Param(param) => match param {
                Param::Volume => "Volume",
                Param::Pan => "Pan",
                Param::PitchBend => "Pitch bend",
                Param::BendRange => "Bend range",
                Param::Tune => "Fine tune",
                Param::KeyShift => "Transpose",
                Param::LfoSpeed => "Vibrato speed",
                Param::LfoDelay => "Vibrato delay",
                Param::ModDepth => "Vibrato depth",
                Param::ModType => "Vibrato type",
                Param::EchoVolume => "Echo volume",
                Param::EchoLength => "Echo length",
                Param::Priority => "Priority",
                Param::Expression => "Expression",
                Param::MasterVolume => "Song volume",
                Param::ModRange => "Vibrato range",
                Param::Sweep => "Pitch sweep",
                Param::Portamento => "Slide on or off",
                Param::PortamentoKey => "Slide from key",
                Param::PortamentoTime => "Slide time",
                Param::Legato => "Join notes",
                Param::Attack => "Attack",
                Param::Decay => "Decay",
                Param::Sustain => "Sustain",
                Param::Release => "Release",
                Param::LfoFade => "Vibrato fade-in",
                Param::TremoloDepth => "Tremolo depth",
                Param::TremoloSpeed => "Tremolo speed",
                Param::TremoloDelay => "Tremolo delay",
                Param::TremoloType => "Tremolo type",
                Param::Surround => "Surround",
                Param::EchoSend => "Echo on or off",
                Param::EchoLeft => "Echo volume, left",
                Param::EchoRight => "Echo volume, right",
                Param::EchoDelay => "Echo delay",
                Param::EchoFeedback => "Echo feedback",
                Param::EchoFilter => "Echo filter",
                Param::PitchModulation => "Follow track before",
                Param::Stall => "Stall vibrato and slides",
                Param::LfoPause => "Vibrato step time",
                Param::TremoloPause => "Tremolo step time",
                Param::SlideStep => "Slide step",
                Param::SlideLength => "Slide steps",
                Param::SlideBack => "Slide steps back",
                Param::SlidePause => "Slide step time",
                Param::SlideDelay => "Slide delay",
            },
        }
    }
}

/// Name, then size as a fraction of a quarter note.
const SNAPS: [(&str, u32, u32); 9] = [
    ("Bar", 4, 1),
    ("1/2", 2, 1),
    ("1/4", 1, 1),
    ("1/8", 1, 2),
    ("1/8 triplet", 1, 3),
    ("1/16", 1, 4),
    ("1/16 triplet", 1, 6),
    ("1/32", 1, 8),
    ("Off", 0, 1),
];

/// What the pressed pointer is doing. Nothing changes in the song until release.
enum Drag {
    Create(Note),
    Move {
        grabbed: Note,
        from: (u32, i32),
        ticks: i64,
        keys: i32,
        /// If released without moving, select only this note.
        index: usize,
    },
    Resize {
        grabbed: Note,
        ticks: i64,
    },
    Box {
        from: (u32, f32),
        to: (u32, f32),
        keep: Selection,
    },
    Velocity {
        last: (f32, i32),
        values: BTreeMap<usize, u8>,
    },
    Values {
        last: (u32, i32),
        stroke: BTreeMap<u32, i32>,
    },
    Keys,
}

impl Drag {
    /// Applies a change to notes; both the preview and the final edit use this.
    fn apply(&self, track: &mut Track, selection: &Selection) -> Option<Selection> {
        match self {
            Drag::Create(note) => Some(track.add_notes(vec![note.clone()])),
            Drag::Move { ticks, keys, .. } => Some(track.move_notes(selection, *ticks, *keys)),
            Drag::Resize { ticks, .. } => Some(track.resize_notes(selection, *ticks)),
            Drag::Velocity { values, .. } => {
                track.set_velocities(values);
                None
            }
            Drag::Box { .. } | Drag::Values { .. } | Drag::Keys => None,
        }
    }

    fn label(&self) -> &'static str {
        match self {
            Drag::Create(_) => "Add note",
            Drag::Move { .. } => "Move notes",
            Drag::Resize { .. } => "Resize notes",
            Drag::Velocity { .. } => "Change velocity",
            _ => "Edit",
        }
    }
}

pub struct Editor {
    pub open: bool,
    pub track: usize,
    pub selection: Selection,
    pub tool: Tool,
    pub snap: usize,
    pub lane: Lane,
    show_others: bool,
    key_height: f32,
    /// Key at the top edge; whole numbers fall between keys.
    top: f32,
    centre: bool,
    drag: Option<Drag>,
    /// Given to new notes: those of the last note touched.
    length: Option<u32>,
    velocity: u8,
    /// Key being heard because of the pointer.
    pub sounding: Option<u8>,
    search: String,
    from_playhead: bool,
    /// Tick under the pointer while it is over the notes.
    pointer: Option<u32>,
    pub message: Option<String>,
    /// Where things were last drawn, for tests to aim at.
    #[cfg(test)]
    pub place: Option<Place>,
}

impl Default for Editor {
    fn default() -> Self {
        Self {
            open: false,
            track: 0,
            selection: Selection::new(),
            tool: Tool::Draw,
            snap: 5,
            lane: Lane::Velocity,
            show_others: true,
            key_height: 11.0,
            top: 84.0,
            centre: true,
            drag: None,
            length: None,
            velocity: 100,
            sounding: None,
            search: String::new(),
            from_playhead: false,
            pointer: None,
            message: None,
            #[cfg(test)]
            place: None,
        }
    }
}

impl Editor {
    pub fn show_track(&mut self, track: usize) {
        self.open = true;
        self.track = track;
        self.centre = true;
        self.forget();
    }

    /// Brings the track's notes into view when next drawn.
    pub fn centre(&mut self) {
        self.centre = true;
    }

    /// Drops everything that refers to particular notes, which may have changed.
    pub fn forget(&mut self) {
        self.selection.clear();
        self.drag = None;
        self.message = None;
    }

    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// Snap distance in ticks.
    fn grid(&self, song: &Song) -> u32 {
        let (_, above, below) = SNAPS[self.snap];
        (u32::from(song.ticks_per_quarter) * above / below).max(1)
    }
}

fn nearest(tick: i64, grid: u32) -> i64 {
    let grid = i64::from(grid);
    (tick + grid / 2).div_euclid(grid) * grid
}

fn edit_track(
    song: SongId,
    track: usize,
    label: &'static str,
    edit: impl FnOnce(&mut Track) -> Option<Selection> + 'static,
) -> PendingEdit {
    PendingEdit::new(song, label, move |song| song.tracks.get_mut(track).and_then(edit))
}

/// Maps keys to the screen.
#[derive(Clone, Copy)]
struct Grid {
    rect: Rect,
    top: f32,
    key_height: f32,
    timeline: Timeline,
}

impl Grid {
    fn y(&self, key: f32) -> f32 {
        self.rect.top() + (self.top - key) * self.key_height
    }

    fn key(&self, y: f32) -> f32 {
        self.top - (y - self.rect.top()) / self.key_height
    }

    fn whole_key(&self, y: f32) -> u8 {
        self.key(y).floor().clamp(0.0, 127.0) as u8
    }

    fn row(&self, key: u8) -> Rect {
        let top = self.y(f32::from(key) + 1.0);
        Rect::from_x_y_ranges(self.rect.x_range(), top..=top + self.key_height)
    }

    fn note(&self, note: &Note) -> Rect {
        let left = self.timeline.x(self.rect, note.start);
        let right = self.timeline.x(self.rect, note.start.saturating_add(note.length)).max(left + 2.0);
        Rect::from_x_y_ranges(left..=right, self.row(note.key).y_range())
    }

    /// Note under the pointer, and whether the pointer is on its right edge.
    fn hit(&self, track: &Track, at: Pos2) -> Option<(usize, bool)> {
        let (index, note) = track.notes.iter().enumerate().rfind(|(_, n)| self.note(n).contains(at))?;
        let rect = self.note(note);
        Some((index, at.x > rect.right() - (rect.width() / 3.0).min(7.0)))
    }
}

#[cfg(test)]
#[derive(Clone, Copy)]
pub struct Place {
    grid: Grid,
    pub lane: Rect,
}

#[cfg(test)]
impl Place {
    pub fn at(&self, tick: u32, key: u8) -> Pos2 {
        pos2(self.grid.timeline.x(self.grid.rect, tick), self.grid.row(key).center().y)
    }
}

impl App {
    pub fn show_piano_roll(&mut self, ui: &mut Ui) {
        let position = self.position();
        let Some((document, id)) = self.document.as_ref().zip(self.song) else { return };
        let Some(song) = document.project.songs.get(&id) else { return };
        let editor = &mut self.editor;
        editor.track = editor.track.min(song.tracks.len().saturating_sub(1));
        let Some(track) = song.tracks.get(editor.track) else { return };
        let index = editor.track;
        let color = track_color(index);

        let area = ui.available_rect_before_wrap();
        ui.allocate_rect(area, Sense::hover());
        let area = area.with_min_y(area.top() + 4.0).with_max_y(area.bottom() - 4.0);
        let lanes = area.with_min_x(area.left() + HEADER_WIDTH);
        let ruler = lanes.with_max_y(lanes.top() + RULER_HEIGHT);
        let lane = lanes.with_min_y(lanes.bottom() - LANE_HEIGHT);
        let rect = Rect::from_min_max(ruler.left_bottom(), pos2(lanes.right(), lane.top() - 4.0));
        let keys = Rect::from_min_max(pos2(rect.left() - KEYS_WIDTH, rect.top()), rect.left_bottom());
        let tools = Rect::from_min_max(area.min, pos2(keys.left() - 8.0, rect.bottom()));
        if rect.height() < 20.0 || rect.width() < 20.0 {
            return;
        }

        // ----- Scrolling -----
        if std::mem::take(&mut editor.centre) {
            let low = track.notes.iter().map(|n| n.key).min().unwrap_or(48);
            let high = track.notes.iter().map(|n| n.key).max().unwrap_or(72);
            editor.top = (f32::from(low) + f32::from(high) + 1.0 + rect.height() / editor.key_height) / 2.0;
        }
        zoom_and_scroll(ui, &mut self.timeline, lanes);
        if ui.rect_contains_pointer(rect.union(keys)) {
            let (scroll, alt, y) = ui.input(|i| {
                (i.smooth_scroll_delta().y, i.modifiers.alt, i.pointer.hover_pos().map_or(0.0, |p| p.y))
            });
            if alt && scroll != 0.0 {
                let fixed = editor.top - (y - rect.top()) / editor.key_height;
                editor.key_height = (editor.key_height * (scroll / 200.0).exp()).clamp(5.0, 30.0);
                editor.top = fixed + (y - rect.top()) / editor.key_height;
            } else {
                editor.top += scroll / editor.key_height;
            }
        }
        let pointer = ui.input(|i| i.pointer.latest_pos());
        if let (
            Some(Drag::Create(_) | Drag::Move { .. } | Drag::Resize { .. } | Drag::Box { .. }),
            Some(at),
        ) = (&editor.drag, pointer)
        {
            // Scroll along when dragging past an edge.
            let past = |at: f32, low: f32, high: f32| (at - high).max(0.0) + (at - low).min(0.0);
            let sideways = past(at.x, rect.left(), rect.right() - 2.0).clamp(-40.0, 40.0);
            let upwards = past(at.y, rect.top(), rect.bottom()).clamp(-40.0, 40.0);
            self.timeline.pan(f64::from(sideways) / 2000.0);
            editor.top -= upwards / 60.0;
            if (sideways, upwards) != (0.0, 0.0) {
                ui.ctx().request_repaint();
            }
        }
        let visible_keys = rect.height() / editor.key_height;
        editor.top = editor.top.clamp(visible_keys.min(128.0), 128.0);

        let grid = Grid { rect, top: editor.top, key_height: editor.key_height, timeline: self.timeline };
        let timeline = self.timeline;
        let snap = if ui.input(|i| i.modifiers.alt) { 1 } else { editor.grid(song) };

        #[cfg(test)]
        {
            editor.place = Some(Place { grid, lane });
        }

        // ----- Pointer -----
        let response = ui.interact(rect, ui.scope_id().with("notes"), Sense::click_and_drag());
        let keys_response = ui.interact(keys, ui.scope_id().with("keys"), Sense::click_and_drag());
        let lane_response = ui.interact(lane, ui.scope_id().with("lane"), Sense::click_and_drag());
        // Either key picks notes one by one.
        let picking = ui.input(|i| i.modifiers.command || i.modifiers.shift);
        let (pressed, down, erase) =
            ui.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down(), i.pointer.secondary_down()));
        let hit = pointer.filter(|_| response.contains_pointer()).and_then(|at| grid.hit(track, at));
        editor.pointer = pointer.filter(|_| response.contains_pointer()).map(|at| timeline.tick(rect, at.x));
        if editor.drag.is_none()
            && let Some((_, edge)) = hit
        {
            ui.ctx().set_cursor_icon(match edge {
                _ if picking => CursorIcon::PointingHand,
                true => CursorIcon::ResizeHorizontal,
                false => CursorIcon::Grab,
            });
        }

        if let Some(at) = pointer.filter(|_| pressed && editor.drag.is_none()) {
            let tick = timeline.tick(rect, at.x);
            if response.contains_pointer() {
                editor.message = None;
                editor.drag = match hit {
                    Some((index, _)) if picking => {
                        if !editor.selection.remove(&index) {
                            editor.selection.insert(index);
                        }
                        None
                    }
                    Some((index, edge)) => {
                        if !editor.selection.contains(&index) {
                            editor.selection = Selection::from([index]);
                        }
                        let grabbed = track.notes[index].clone();
                        (editor.length, editor.velocity) = (Some(grabbed.length), grabbed.velocity);
                        Some(if edge {
                            Drag::Resize { grabbed, ticks: 0 }
                        } else {
                            let from = (tick, grid.key(at.y).floor() as i32);
                            Drag::Move { grabbed, from, ticks: 0, keys: 0, index }
                        })
                    }
                    None if editor.tool == Tool::Draw && !picking => {
                        editor.selection.clear();
                        Some(Drag::Create(Note {
                            start: tick / snap * snap,
                            length: editor.length.unwrap_or(snap),
                            key: grid.whole_key(at.y),
                            velocity: editor.velocity,
                            instrument: None,
                        }))
                    }
                    None => {
                        // Missing a note doesn't lose the ones already picked.
                        let keep = if picking { editor.selection.clone() } else { Selection::new() };
                        let from = (tick, grid.key(at.y));
                        Some(Drag::Box { from, to: from, keep })
                    }
                };
            } else if keys_response.contains_pointer() {
                editor.drag = Some(Drag::Keys);
            } else if lane_response.contains_pointer() {
                editor.drag = Some(match editor.lane {
                    Lane::Velocity => {
                        Drag::Velocity { last: (at.x, value_at(lane, at.y, 1, 127)), values: BTreeMap::new() }
                    }
                    _ => {
                        let (low, high, _) = lane_range(&document.project, editor.lane);
                        Drag::Values {
                            last: (tick, value_at(lane, at.y, low, high)),
                            stroke: BTreeMap::new(),
                        }
                    }
                });
            }
        }

        // Curves need a finer grid than notes usually do.
        let fine = snap.min((u32::from(song.ticks_per_quarter) / 4).max(1));
        if let Some(at) = pointer.filter(|_| down) {
            let tick = timeline.tick(rect, at.x);
            match &mut editor.drag {
                Some(Drag::Create(note)) => {
                    let end = nearest(tick.into(), snap);
                    // A click keeps the last length; dragging sets a new one.
                    if response.dragged() {
                        note.length = (end - i64::from(note.start)).max(snap.into()) as u32;
                    }
                }
                Some(Drag::Move { grabbed, from, ticks, keys, .. }) if response.dragged() => {
                    let moved = i64::from(tick) - i64::from(from.0);
                    // Vertical drags shouldn't nudge notes that are off the grid.
                    *ticks = if moved.unsigned_abs() * 2 < u64::from(snap) {
                        0
                    } else {
                        nearest(i64::from(grabbed.start) + moved, snap) - i64::from(grabbed.start)
                    };
                    *keys = grid.key(at.y).floor() as i32 - from.1;
                }
                Some(Drag::Resize { grabbed, ticks }) if response.dragged() => {
                    let end = nearest(tick.into(), snap)
                        .max(i64::from(grabbed.start) + i64::from(snap.min(grabbed.length)));
                    *ticks = end - i64::from(grabbed.start) - i64::from(grabbed.length);
                    ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                }
                Some(Drag::Box { from, to, keep }) => {
                    *to = (tick, grid.key(at.y));
                    let (left, right) = (from.0.min(to.0), from.0.max(to.0));
                    let (low, high) = (from.1.min(to.1), from.1.max(to.1));
                    let inside = |n: &Note| {
                        n.start <= right
                            && n.start.saturating_add(n.length) > left
                            && f32::from(n.key) < high
                            && f32::from(n.key) + 1.0 > low
                    };
                    editor.selection = keep.clone();
                    if response.dragged() {
                        let found = track.notes.iter().enumerate().filter(|(_, n)| inside(n)).map(|(i, _)| i);
                        editor.selection.extend(found);
                    }
                }
                Some(Drag::Velocity { last, values }) => {
                    let value = value_at(lane, at.y, 1, 127);
                    let (left, right) = (last.0.min(at.x) - 4.0, last.0.max(at.x) + 4.0);
                    for (i, note) in track.notes.iter().enumerate() {
                        let wanted = editor.selection.is_empty() || editor.selection.contains(&i);
                        if wanted && (left..=right).contains(&timeline.x(rect, note.start)) {
                            values.insert(i, value as u8);
                        }
                    }
                    *last = (at.x, value);
                }
                Some(Drag::Values { last, stroke }) => {
                    let (low, high, _) = lane_range(&document.project, editor.lane);
                    let now = (tick, value_at(lane, at.y, low, high));
                    draw_stroke(stroke, *last, now, fine);
                    *last = now;
                }
                _ => {}
            }
        }

        // ----- Release -----
        let selection = editor.selection.clone();
        let mut preview = None;
        if let Some(drag) = &editor.drag {
            let mut changed = track.clone();
            if let Some(selection) = drag.apply(&mut changed, &selection) {
                preview = Some((changed, selection));
            } else if matches!(drag, Drag::Velocity { .. }) {
                preview = Some((changed, selection.clone()));
            }
        }
        if !down && let Some(drag) = editor.drag.take() {
            match drag {
                Drag::Move { ticks: 0, keys: 0, index, .. } => editor.selection = Selection::from([index]),
                Drag::Resize { ticks: 0, .. } | Drag::Box { .. } | Drag::Keys => {}
                Drag::Values { stroke, .. } => {
                    let (_, _, default) = lane_range(&document.project, editor.lane);
                    self.edits.push(finish_stroke(id, index, editor.lane, song, stroke, fine, default));
                }
                drag => {
                    match &drag {
                        Drag::Create(note) => editor.length = Some(note.length),
                        Drag::Resize { grabbed, ticks } => {
                            editor.length = Some((i64::from(grabbed.length) + ticks).max(1) as u32);
                        }
                        Drag::Velocity { last, .. } => editor.velocity = last.1 as u8,
                        _ => {}
                    }
                    let label = drag.label();
                    self.edits.push(edit_track(id, index, label, move |track| drag.apply(track, &selection)));
                }
            }
        }
        if editor.drag.is_none() && erase {
            if let Some((note, _)) = hit {
                editor.selection.clear();
                let edit = edit_track(id, index, "Delete notes", move |track| {
                    track.remove_notes(&Selection::from([note]));
                    Some(Selection::new())
                });
                // Sweeping over several notes is one step to undo.
                self.edits.push(edit.joined());
            } else if let Some(at) = pointer.filter(|_| lane_response.contains_pointer()) {
                self.edits.extend(erase_point(id, index, editor.lane, song, &timeline, lane, at.x));
            }
        }

        // ----- Sound -----
        let heard = match &editor.drag {
            Some(Drag::Create(note)) => Some((note.start, note.key)),
            Some(Drag::Move { grabbed, keys, .. }) => {
                Some((grabbed.start, (i32::from(grabbed.key) + keys).clamp(0, 127) as u8))
            }
            Some(Drag::Keys) => pointer.map(|at| (position, grid.whole_key(at.y))),
            _ => None,
        };
        if heard.map(|(_, key)| key) != editor.sounding
            && let Some(player) = &mut self.player
        {
            if let Some(key) = editor.sounding.take() {
                player.note_off(key);
            }
            if let Some((tick, key)) = heard
                && let Some(instrument) = track.instrument_at(tick)
            {
                player.note_on(&document.bank, instrument, key, editor.velocity);
                editor.sounding = Some(key);
            }
        }

        // ----- Drawing -----
        draw_ruler(ui, song, ruler, &timeline, song.end().max(1));
        let shown =
            preview.as_ref().map_or((track, &editor.selection), |(track, selection)| (track, selection));
        draw_keys(ui, &grid, keys, editor.sounding);
        draw_rows(ui, &grid);
        draw_grid(ui, song, rect, &timeline, song.end());
        draw_snap(ui, &grid, snap, song.end());
        let painter = ui.painter_at(rect);
        let (first, last) = timeline.visible();
        let on_screen = |n: &&Note| n.start <= last && n.start.saturating_add(n.length) >= first;
        if editor.show_others {
            for (other, track) in song.tracks.iter().enumerate().filter(|(i, _)| *i != index) {
                let ghost = track_color(other).gamma_multiply(0.28);
                for note in track.notes.iter().filter(on_screen) {
                    painter.rect_filled(grid.note(note).shrink2(vec2(0.0, 1.0)), 2.0, ghost);
                }
            }
        }
        let bright = ui.visuals().strong_text_color();
        if let Some(range) = track.loop_range {
            let x = timeline.x(rect, range.start);
            painter.vline(x, rect.y_range(), Stroke::new(1.5, color));
            painter.text(
                pos2(x + 4.0, rect.bottom() - 3.0),
                Align2::LEFT_BOTTOM,
                "Loop",
                FontId::proportional(11.0),
                color,
            );
        }
        for (i, note) in shown.0.notes.iter().enumerate().filter(|(_, n)| on_screen(n)) {
            let selected = shown.1.contains(&i);
            let at = grid.note(note).shrink2(vec2(0.5, 0.5));
            let strength = 0.45 + 0.55 * f32::from(note.velocity) / 127.0;
            let base = ui.visuals().extreme_bg_color;
            let sounding = position > 0 && (note.start..note.start + note.length).contains(&position);
            let fill =
                if sounding { color.lerp_to_gamma(bright, 0.5) } else { base.lerp_to_gamma(color, strength) };
            painter.rect_filled(at, 2.0, fill);
            if selected {
                painter.rect_stroke(at, 2.0, Stroke::new(1.5, bright), StrokeKind::Inside);
            }
            if at.height() >= 11.0 && at.width() >= 26.0 {
                let text = painter.with_clip_rect(at.intersect(rect));
                let font = FontId::proportional(10.0);
                text.text(
                    at.left_center() + vec2(4.0, 0.0),
                    Align2::LEFT_CENTER,
                    key_name(note.key),
                    font,
                    base,
                );
            }
        }
        let mut free_from = f32::MIN;
        for change in track.programs.iter().filter(|p| (first..=last).contains(&p.tick)) {
            let name = change.instrument.and_then(|id| document.project.instruments.get(&id));
            let name = name.map_or("Unreadable instrument", |i| &i.name);
            let at = pos2(timeline.x(rect, change.tick) + 4.0, rect.top() + 3.0);
            // Where changes crowd together, name only those there's room for.
            if at.x < free_from {
                continue;
            }
            let drawn = painter.text(
                at,
                Align2::LEFT_TOP,
                name,
                FontId::proportional(11.0),
                ui.visuals().weak_text_color(),
            );
            free_from = drawn.right() + 8.0;
        }
        if let Some(Drag::Box { from, to, .. }) = &editor.drag {
            let corner = |p: &(u32, f32)| pos2(timeline.x(rect, p.0), grid.y(p.1));
            let selected = Rect::from_two_pos(corner(from), corner(to));
            let accent = ui.visuals().selection.bg_fill;
            painter.rect(
                selected,
                0.0,
                accent.gamma_multiply(0.25),
                Stroke::new(1.0, accent),
                StrokeKind::Inside,
            );
        }
        let playhead = Stroke::new(1.5, bright);
        painter.vline(timeline.x(rect, position), rect.y_range(), playhead);
        if song.tracks.iter().all(|t| t.notes.is_empty()) && editor.drag.is_none() {
            let hint = "Click to add a note. Drag to make it longer.";
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                hint,
                FontId::proportional(14.0),
                ui.visuals().text_color(),
            );
        }

        let stroke = match &editor.drag {
            Some(Drag::Values { stroke, .. }) => Some(stroke),
            _ => None,
        };
        let hovered = pointer.filter(|_| lane_response.contains_pointer());
        draw_lane(ui, &document.project, song, shown, editor.lane, &timeline, lane, stroke, color, hovered);
        ui.painter_at(lane).vline(timeline.x(rect, position), lane.y_range(), playhead);
        if let Some(tick) = seek_response(ui, ruler, "roll ruler", &timeline) {
            self.actions.push(crate::app::Action::Seek(tick));
        }

        // ----- Tools -----
        let builder = egui::UiBuilder::new().max_rect(tools.shrink2(vec2(4.0, 0.0))).id_salt("tools");
        ui.scope_builder(builder, |ui| self.show_tools(ui, id, position));
        let beside =
            Rect::from_min_max(pos2(area.left() + 4.0, lane.top()), pos2(lane.left() - 8.0, lane.bottom()));
        let builder = egui::UiBuilder::new().max_rect(beside).id_salt("lane tools");
        ui.scope_builder(builder, |ui| self.show_lane_tools(ui));
    }

    fn show_tools(&mut self, ui: &mut Ui, id: SongId, position: u32) {
        let Some(document) = &self.document else { return };
        let project = &document.project;
        let song = &project.songs[&id];
        let editor = &mut self.editor;
        let index = editor.track;
        let track = &song.tracks[index];
        ScrollArea::vertical().id_salt("tools").auto_shrink(false).show(ui, |ui| {
            let mut name = track.name.clone();
            let response = ui.add(TextEdit::singleline(&mut name).desired_width(f32::INFINITY));
            if response.on_hover_text("Track name").changed() {
                let edit = edit_track(id, index, "Rename track", move |track| {
                    track.name = name;
                    None
                });
                self.edits.push(edit.joined());
            }

            let current = track.instrument_at(position);
            let name =
                current.and_then(|id| project.instruments.get(&id)).map_or("No instrument", |i| &i.name);
            let size = vec2(ui.available_width(), 0.0);
            let button = ui.add(egui::Button::new(name).truncate().min_size(size));
            let button = button.on_hover_text("Choose this track's instrument");
            Popup::menu(&button).close_behavior(PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
                if let Some(chosen) = show_instrument_choice(ui, editor, project, song, track, current) {
                    let program = project.program_of(song.bank, chosen);
                    let from = editor.from_playhead.then_some(position);
                    self.edits.push(edit_track(id, index, "Change instrument", move |track| {
                        track.set_instrument(chosen, program, from);
                        None
                    }));
                    ui.close();
                }
            });

            ui.horizontal(|ui| {
                ui.selectable_value(&mut editor.tool, Tool::Draw, "Draw").on_hover_text(
                    "Click to add notes, drag their right edge to resize, right-click to delete (D)",
                );
                ui.selectable_value(&mut editor.tool, Tool::Select, "Select")
                    .on_hover_text("Drag a box around notes (S). With Draw, hold Ctrl to do the same. Ctrl+click picks single notes");
            });
            ui.horizontal(|ui| {
                ui.weak("Snap");
                egui::ComboBox::from_id_salt("snap").width(84.0).selected_text(SNAPS[editor.snap].0).show_ui(
                    ui,
                    |ui| {
                        for (i, (name, ..)) in SNAPS.iter().enumerate() {
                            ui.selectable_value(&mut editor.snap, i, *name);
                        }
                    },
                );
            })
            .response
            .on_hover_text("Hold Alt to ignore snapping");
            ui.horizontal(|ui| {
                let some = !editor.selection.is_empty();
                for (name, enabled, hint, command) in [
                    ("Copy", some, "Copy the selected notes (Ctrl+C)", ViewportCommand::RequestCopy),
                    ("Cut", some, "Copy the selected notes and remove them (Ctrl+X)", ViewportCommand::RequestCut),
                    (
                        "Paste",
                        true,
                        "Paste notes at the playhead. Ctrl+V pastes at the mouse pointer",
                        ViewportCommand::RequestPaste,
                    ),
                ] {
                    if ui.add_enabled(enabled, egui::Button::new(name)).on_hover_text(hint).clicked() {
                        ui.ctx().send_viewport_cmd(command);
                    }
                }
            });
            ui.checkbox(&mut editor.show_others, "Other tracks");
            ui.horizontal(|ui| {
                let quantise = egui::Button::new("Quantise");
                if ui
                    .add_enabled(!track.notes.is_empty(), quantise)
                    .on_hover_text("Move the selected notes, or all of them, onto the snap grid (Q)")
                    .clicked()
                {
                    self.edits.push(quantise_edit(editor, id, song));
                }
                if ui.button("Close").on_hover_text("Close the piano roll").clicked() {
                    editor.open = false;
                }
            });
            if let Some(message) = &editor.message {
                ui.colored_label(ui.visuals().warn_fg_color, message);
            } else if !editor.selection.is_empty() {
                ui.weak(format!("{} selected", editor.selection.len()))
                    .on_hover_text("Drag one of them to move them all. Esc to select nothing");
            } else if !track.notes.is_empty() {
                ui.weak("Ctrl+click notes to select several");
            }
            if !track.raw.is_empty() {
                let kinds: std::collections::BTreeSet<_> =
                    track.raw.iter().map(|r| r.label.as_str()).collect();
                ui.weak(format!("{} other commands", track.raw.len())).on_hover_text(format!(
                    "Commands for the game itself, kept but not played: {}",
                    kinds.into_iter().collect::<Vec<_>>().join(", ")
                ));
            }
        });
    }

    fn show_lane_tools(&mut self, ui: &mut Ui) {
        let Some(document) = &self.document else { return };
        let editor = &mut self.editor;
        egui::ComboBox::from_id_salt("lane")
            .width(ui.available_width() - 4.0)
            .selected_text(editor.lane.name())
            .show_ui(ui, |ui| {
                let params = document.project.driver.params.iter().map(|p| Lane::Param(p.param));
                for lane in [Lane::Velocity, Lane::Tempo].into_iter().chain(params) {
                    ui.selectable_value(&mut editor.lane, lane, lane.name());
                }
            });
        ui.label(
            RichText::new(match editor.lane {
                Lane::Velocity if editor.selection.is_empty() => "Drag across the bars",
                Lane::Velocity => "Changes selected notes",
                _ => "Drag to draw, right-click to remove points",
            })
            .weak()
            .size(11.5),
        );
    }

    /// Keys that act on notes. Call only while the piano roll has the user's attention.
    pub fn editor_shortcuts(&mut self, ctx: &egui::Context) {
        let position = self.position();
        let Some((document, id)) = self.document.as_ref().zip(self.song) else { return };
        let Some(song) = document.project.songs.get(&id) else { return };
        let editor = &mut self.editor;
        let index = editor.track;
        let Some(track) = song.tracks.get(index) else { return };
        if editor.drag.is_some() {
            return;
        }
        let snap = editor.grid(song);
        let selection = editor.selection.clone();
        let mut edits = Vec::new();
        let mut push = |label, edit: TrackEdit| {
            edits.push(edit_track(id, index, label, edit));
        };

        let mut copy = false;
        let mut remove = false;
        let mut paste = None;
        ctx.input_mut(|input| {
            for event in &input.events {
                match event {
                    Event::Copy => copy = true,
                    Event::Cut => (copy, remove) = (true, true),
                    Event::Paste(text) => paste = Some(notes_from_text(text, song.ticks_per_quarter)),
                    _ => {}
                }
            }
            if input.consume_key(Modifiers::COMMAND, Key::A) {
                editor.selection = (0..track.notes.len()).collect();
            }
            if input.consume_key(Modifiers::COMMAND, Key::D) {
                let notes = track.copy_notes(&selection);
                let length = notes.iter().map(|n| n.start + n.length).max().unwrap_or(0);
                let first = selection.iter().filter_map(|i| track.notes.get(*i)).map(|n| n.start).min();
                if let Some(first) = first {
                    let at = first + length.div_ceil(snap) * snap;
                    let (notes, message) = place(track, notes, at);
                    editor.message = message;
                    push("Duplicate notes", Box::new(move |track| Some(track.add_notes(notes))));
                }
            }
            for key in [Key::Delete, Key::Backspace] {
                remove |= input.consume_key(Modifiers::NONE, key);
            }
            let step = i64::from(snap);
            for (modifiers, key, ticks, keys) in [
                (Modifiers::SHIFT, Key::ArrowUp, 0, 12),
                (Modifiers::SHIFT, Key::ArrowDown, 0, -12),
                (Modifiers::NONE, Key::ArrowUp, 0, 1),
                (Modifiers::NONE, Key::ArrowDown, 0, -1),
                (Modifiers::NONE, Key::ArrowLeft, -step, 0),
                (Modifiers::NONE, Key::ArrowRight, step, 0),
            ] {
                if !selection.is_empty() && input.consume_key(modifiers, key) {
                    let selection = selection.clone();
                    push(
                        "Move notes",
                        Box::new(move |track| Some(track.move_notes(&selection, ticks, keys))),
                    );
                }
            }
            if input.consume_key(Modifiers::NONE, Key::Escape) {
                editor.selection.clear();
            }
            if input.consume_key(Modifiers::NONE, Key::D) {
                editor.tool = Tool::Draw;
            }
            if input.consume_key(Modifiers::NONE, Key::S) {
                editor.tool = Tool::Select;
            }
            if input.consume_key(Modifiers::NONE, Key::Q) && !track.notes.is_empty() {
                self.edits.push(quantise_edit(editor, id, song));
            }
        });
        if copy && !selection.is_empty() {
            ctx.copy_text(notes_to_text(track.copy_notes(&selection), song.ticks_per_quarter));
        }
        if remove && !selection.is_empty() {
            push(
                "Delete notes",
                Box::new(move |track| {
                    track.remove_notes(&selection);
                    Some(Selection::new())
                }),
            );
        }
        match paste {
            Some(Some(notes)) => {
                let at = editor.pointer.unwrap_or(position) / snap * snap;
                let (notes, message) = place(track, notes, at);
                editor.message = message;
                if !notes.is_empty() {
                    // The playhead may be off screen; the pointer never is.
                    let (first, last) = self.timeline.visible();
                    if editor.pointer.is_none() && !(first..last).contains(&at) {
                        self.timeline.centre_on(at.into());
                    }
                    push("Paste notes", Box::new(move |track| Some(track.add_notes(notes))));
                }
            }
            Some(None) => editor.message = Some("There are no copied notes to paste.".into()),
            None => {}
        }
        self.edits.extend(edits);
    }
}

type TrackEdit = Box<dyn FnOnce(&mut Track) -> Option<Selection>>;

fn quantise_edit(editor: &Editor, id: SongId, song: &Song) -> PendingEdit {
    let (snap, selection) = (editor.grid(song), editor.selection.clone());
    edit_track(id, editor.track, "Quantise", move |track| {
        if selection.is_empty() {
            let all = (0..track.notes.len()).collect();
            track.quantise(&all, snap);
            return Some(selection);
        }
        Some(track.quantise(&selection, snap))
    })
}

/// Moves copied notes to `at`. Those past the end of a loop could never be heard or
/// seen, and those already there would only be doubled, so both are left out and the
/// user is told.
fn place(track: &Track, notes: Vec<Note>, at: u32) -> (Vec<Note>, Option<String>) {
    let total = notes.len();
    let mut notes: Vec<Note> = notes
        .into_iter()
        .map(|note| Note { start: note.start.saturating_add(at), ..note })
        .filter(|note| track.loop_range.is_none() || note.start < track.end)
        .collect();
    let lost = total - notes.len();
    let fitting = notes.len();
    notes.retain(|note| !track.notes.iter().any(|n| (n.start, n.key) == (note.start, note.key)));
    let message = match lost {
        0 if fitting > 0 && notes.is_empty() => Some("Those notes are already here.".into()),
        0 => None,
        1 => Some("1 note didn't fit. Make the song longer first.".into()),
        _ => Some(format!("{lost} notes didn't fit. Make the song longer first.")),
    };
    (notes, message)
}

/// Lets the user pick an instrument; those in the song's own bank come first.
fn show_instrument_choice(
    ui: &mut Ui,
    editor: &mut Editor,
    project: &Project,
    song: &Song,
    track: &Track,
    current: Option<InstrumentId>,
) -> Option<InstrumentId> {
    ui.set_width(300.0);
    let search = TextEdit::singleline(&mut editor.search).hint_text("Search name or type");
    ui.add(search.desired_width(f32::INFINITY));
    ui.horizontal(|ui| {
        ui.weak("Change");
        ui.selectable_value(&mut editor.from_playhead, false, "Whole track");
        ui.selectable_value(&mut editor.from_playhead, true, "From the playhead");
    });
    if track.programs.len() > 1 && !editor.from_playhead {
        ui.weak(format!("Replaces {} instrument changes.", track.programs.len()));
    }
    ui.separator();
    let wanted = editor.search.trim().to_lowercase();
    let matches = |id: &InstrumentId| {
        project.instruments.get(id).is_some_and(|i| {
            let kind = crate::browser::instrument_kind(project, *id);
            wanted.is_empty() || i.name.to_lowercase().contains(&wanted) || kind.contains(&wanted)
        })
    };
    let own: std::collections::BTreeSet<InstrumentId> = song
        .bank
        .and_then(|id| project.banks.get(&id))
        .map(|b| b.programs.values().copied().collect())
        .unwrap_or_default();
    let others = project.instruments.keys().filter(|id| !own.contains(id));
    let listed: Vec<(InstrumentId, bool)> = own
        .iter()
        .map(|id| (*id, true))
        .chain(others.map(|id| (*id, false)))
        .filter(|(id, _)| matches(id))
        .collect();
    if listed.is_empty() {
        ui.weak("No instruments match.");
    }
    let mut chosen = None;
    let row = ui.spacing().interact_size.y;
    ScrollArea::vertical().max_height(300.0).show_rows(ui, row, listed.len(), |ui, range| {
        for (id, in_bank) in &listed[range] {
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let kind = crate::browser::instrument_kind(project, *id);
                    let kind = RichText::new(if *in_bank {
                        format!("{kind}, this song's set")
                    } else {
                        kind.into()
                    });
                    ui.label(kind.weak().size(11.0));
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        let name = project.instruments[id].name.as_str();
                        let button = egui::Button::selectable(current == Some(*id), name).truncate();
                        if ui.add(button).clicked() {
                            chosen = Some(*id);
                        }
                    });
                });
            });
        }
    });
    chosen
}

// ----- Value lanes -----

/// Lowest, highest and default value.
fn lane_range(project: &Project, lane: Lane) -> (i32, i32, i32) {
    match lane {
        Lane::Velocity => (1, 127, 100),
        Lane::Tempo => (SLOWEST as i32, FASTEST as i32, 120),
        Lane::Param(param) => project.driver.param(param).map_or((0, 127, 0), |s| (s.min, s.max, s.default)),
    }
}

fn value_at(lane: Rect, y: f32, low: i32, high: i32) -> i32 {
    let inner = lane.shrink2(vec2(0.0, 4.0));
    let fraction = ((inner.bottom() - y) / inner.height()).clamp(0.0, 1.0);
    low + (fraction * (high - low) as f32).round() as i32
}

fn y_of(lane: Rect, value: f64, low: i32, high: i32) -> f32 {
    let inner = lane.shrink2(vec2(0.0, 4.0));
    let fraction = ((value - f64::from(low)) / f64::from((high - low).max(1))).clamp(0.0, 1.0);
    inner.bottom() - fraction as f32 * inner.height()
}

/// Fills every grid step between two pointer positions, so fast strokes have no gaps.
fn draw_stroke(stroke: &mut BTreeMap<u32, i32>, from: (u32, i32), to: (u32, i32), grid: u32) {
    let (left, right) = if from.0 <= to.0 { (from, to) } else { (to, from) };
    for step in left.0 / grid..=right.0 / grid {
        let tick = step * grid;
        let along = f64::from(tick.clamp(left.0, right.0) - left.0) / f64::from((right.0 - left.0).max(1));
        stroke.insert(tick, (f64::from(left.1) + f64::from(right.1 - left.1) * along).round() as i32);
    }
    stroke.insert(to.0 / grid * grid, to.1);
}

/// Values after a stroke go back to what they were before it.
fn finish_stroke(
    id: SongId,
    index: usize,
    lane: Lane,
    song: &Song,
    mut stroke: BTreeMap<u32, i32>,
    grid: u32,
    default: i32,
) -> PendingEdit {
    let after = stroke.keys().next_back().map_or(0, |last| last + grid);
    let inside = after < song.end();
    match lane {
        Lane::Param(param) => {
            let before = song.tracks[index].value_at(param, after).unwrap_or(default);
            edit_track(id, index, "Draw values", move |track| {
                if inside {
                    stroke.insert(after, before);
                }
                track.write_points(param, &stroke);
                None
            })
        }
        _ => {
            let before = song.tempo_at(after);
            let mut stroke: BTreeMap<u32, f64> =
                stroke.into_iter().map(|(tick, value)| (tick, value.into())).collect();
            if inside {
                stroke.insert(after, before);
            }
            PendingEdit::new(id, "Draw tempo", move |song| {
                song.write_tempo(&stroke);
                None
            })
        }
    }
}

fn erase_point(
    id: SongId,
    index: usize,
    lane: Lane,
    song: &Song,
    timeline: &Timeline,
    rect: Rect,
    x: f32,
) -> Option<PendingEdit> {
    let near = |tick: &u32| (timeline.x(rect, *tick) - x).abs() < 6.0;
    match lane {
        Lane::Velocity => None,
        Lane::Tempo => {
            // The first point is the song's starting tempo and has to stay.
            let tick = song.tempo.iter().skip(1).map(|t| t.tick).find(near)?;
            let edit = PendingEdit::new(id, "Remove points", move |song| {
                song.tempo.retain(|t| t.tick != tick);
                None
            });
            Some(edit.joined())
        }
        Lane::Param(param) => {
            let tick = song.tracks[index].automation.get(&param)?.iter().map(|p| p.tick).find(near)?;
            let edit = edit_track(id, index, "Remove points", move |track| {
                track.remove_point(param, tick);
                None
            });
            Some(edit.joined())
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_lane(
    ui: &Ui,
    project: &Project,
    song: &Song,
    (track, selection): (&Track, &Selection),
    lane: Lane,
    timeline: &Timeline,
    rect: Rect,
    stroke: Option<&BTreeMap<u32, i32>>,
    color: Color32,
    hovered: Option<Pos2>,
) {
    let painter = ui.painter_at(rect);
    let visuals = ui.visuals();
    painter.rect_filled(rect, 3.0, visuals.extreme_bg_color);
    draw_grid(ui, song, rect, timeline, song.end());
    let (low, high, default) = lane_range(project, lane);
    let (first, last) = timeline.visible();
    let y = |value: f64| y_of(rect, value, low, high);
    if low < 0 && high > 0 {
        let middle = Stroke::new(1.0, visuals.weak_text_color().gamma_multiply(0.4));
        painter.hline(rect.x_range(), y(0.0), middle);
    }
    match lane {
        Lane::Velocity => {
            for (i, note) in track.notes.iter().enumerate().filter(|(_, n)| (first..=last).contains(&n.start))
            {
                let faded = !selection.is_empty() && !selection.contains(&i);
                let color = if faded { color.gamma_multiply(0.4) } else { color };
                let (x, top) = (timeline.x(rect, note.start) + 1.0, y(note.velocity.into()));
                painter.vline(x, top..=rect.bottom(), Stroke::new(2.0, color));
                painter.circle_filled(pos2(x, top), 3.0, color);
            }
        }
        _ => {
            let points: Vec<(u32, f64)> = match lane {
                Lane::Param(param) => {
                    let points = track.automation.get(&param).map_or(&[][..], |lane| lane);
                    points.iter().map(|p| (p.tick, p.value.into())).collect()
                }
                _ => song.tempo.iter().map(|t| (t.tick, t.bpm)).collect(),
            };
            let mut line = Vec::new();
            let mut value = points.first().filter(|p| p.0 == 0).map_or(default.into(), |p| p.1);
            line.push(pos2(timeline.x(rect, 0).max(rect.left() - 5.0), y(value)));
            for (tick, next) in &points {
                let x = timeline.x(rect, *tick).clamp(rect.left() - 5.0, rect.right() + 5.0);
                line.push(pos2(x, y(value)));
                line.push(pos2(x, y(*next)));
                if (first..=last).contains(tick) {
                    painter.circle_filled(pos2(x, y(*next)), 2.5, color);
                }
                value = *next;
            }
            line.push(pos2(rect.right() + 5.0, y(value)));
            painter.add(Shape::line(line, Stroke::new(1.5, color)));
            if let Some(stroke) = stroke {
                let bright = Stroke::new(2.0, visuals.strong_text_color());
                let line = stroke.iter().map(|(t, v)| pos2(timeline.x(rect, *t), y(f64::from(*v)))).collect();
                painter.add(Shape::line(line, bright));
            }
        }
    }
    if let Some(at) = hovered {
        let text = value_at(rect, at.y, low, high).to_string();
        let left = at.x > rect.right() - 50.0;
        let (offset, align) = if left { (-10.0, Align2::RIGHT_BOTTOM) } else { (10.0, Align2::LEFT_BOTTOM) };
        let at = pos2(at.x + offset, at.y.max(rect.top() + 16.0));
        painter.text(at, align, text, FontId::proportional(12.0), visuals.strong_text_color());
    }
}

// ----- Background -----

fn draw_rows(ui: &Ui, grid: &Grid) {
    let painter = ui.painter_at(grid.rect);
    let visuals = ui.visuals();
    painter.rect_filled(grid.rect, 0.0, visuals.extreme_bg_color);
    let line = visuals.weak_text_color();
    for key in grid.whole_key(grid.rect.bottom())..=grid.whole_key(grid.rect.top()) {
        let row = grid.row(key);
        if !is_black(key) {
            painter.rect_filled(row, 0.0, visuals.faint_bg_color.gamma_multiply(1.5));
        }
        if key.is_multiple_of(12) {
            painter.hline(row.x_range(), row.bottom(), Stroke::new(1.0, line.gamma_multiply(0.35)));
        }
    }
}

fn draw_snap(ui: &Ui, grid: &Grid, snap: u32, end: u32) {
    if snap > 1 && grid.timeline.pixels(grid.rect, snap) >= 9.0 {
        let painter = ui.painter_at(grid.rect);
        let stroke = Stroke::new(1.0, ui.visuals().weak_text_color().gamma_multiply(0.07));
        for tick in crate::song_view::marks(&grid.timeline, snap, end) {
            painter.vline(grid.timeline.x(grid.rect, tick), grid.rect.y_range(), stroke);
        }
    }
}

fn draw_keys(ui: &Ui, grid: &Grid, rect: Rect, sounding: Option<u8>) {
    let painter = ui.painter_at(rect);
    let hovered = ui.input(|i| i.pointer.hover_pos()).filter(|at| rect.union(grid.rect).contains(*at));
    let hovered = hovered.map(|at| grid.whole_key(at.y));
    for key in grid.whole_key(rect.bottom())..=grid.whole_key(rect.top()) {
        let row = Rect::from_x_y_ranges(rect.x_range(), grid.row(key).y_range());
        let (fill, ink) = if is_black(key) { (40, 200) } else { (235, 70) };
        let fill =
            if sounding == Some(key) { ui.visuals().selection.bg_fill } else { Color32::from_gray(fill) };
        painter.rect_filled(row, 0.0, fill);
        painter.hline(row.x_range(), row.bottom(), Stroke::new(0.5, Color32::from_gray(120)));
        if key.is_multiple_of(12) || hovered == Some(key) {
            let at = row.right_center() - vec2(4.0, 0.0);
            let font = FontId::proportional((grid.key_height + 0.5).clamp(9.0, 12.0));
            painter.text(at, Align2::RIGHT_CENTER, key_name(key), font, Color32::from_gray(ink));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strokes_have_no_gaps_and_end_at_the_pointer() {
        let mut stroke = BTreeMap::new();
        draw_stroke(&mut stroke, (10, 0), (31, 21), 6);
        assert_eq!(stroke.keys().copied().collect::<Vec<_>>(), [6, 12, 18, 24, 30]);
        assert_eq!((stroke[&6], stroke[&18], stroke[&30]), (0, 8, 21));
        draw_stroke(&mut stroke, (31, 21), (12, 5), 6);
        assert_eq!(stroke[&12], 5, "drawing back over it replaces it");
    }

    #[test]
    fn snapping() {
        assert_eq!([0, 2, 3, 8, 9].map(|t| nearest(t, 6)), [0, 0, 6, 6, 12]);
        assert_eq!(nearest(-4, 6), -6);
    }
}
