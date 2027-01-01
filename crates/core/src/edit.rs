//! Editing operations on songs and tracks. Notes have no identity of their own, so
//! operations that move them return where the selected ones ended up.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::model::*;

/// Indices into a track's notes.
pub type Selection = BTreeSet<usize>;

const NEW_SONG_BARS: u32 = 8;

impl Track {
    pub fn blank(
        name: String,
        instrument: Option<InstrumentId>,
        program: u16,
        end: u32,
        volume: i32,
    ) -> Self {
        Self {
            name,
            programs: vec![ProgramChange { tick: 0, program, instrument }],
            automation: BTreeMap::from([(Param::Volume, vec![Point { tick: 0, value: volume }])]),
            end,
            ..Default::default()
        }
    }

    /// The instrument that a note starting at `tick` would use.
    pub fn instrument_at(&self, tick: u32) -> Option<InstrumentId> {
        self.programs[..self.programs.partition_point(|p| p.tick <= tick)].last()?.instrument
    }

    pub fn instrument_of(&self, note: &Note) -> Option<InstrumentId> {
        note.instrument.or_else(|| self.instrument_at(note.start))
    }

    /// Replaces the notes, sorting them and following the marked ones.
    fn rebuild(&mut self, mut notes: Vec<(Note, bool)>) -> Selection {
        notes.sort_by_key(|(note, _)| (note.start, note.key));
        let selection = notes.iter().enumerate().filter(|(_, (_, marked))| *marked).map(|(i, _)| i).collect();
        self.notes = notes.into_iter().map(|(note, _)| note).collect();
        // Looping tracks keep their length: a longer one would change the loop.
        if self.loop_range.is_none() {
            let last = self.notes.iter().map(|n| n.start.saturating_add(n.length)).max().unwrap_or(0);
            self.end = self.end.max(last);
        }
        selection
    }

    fn change(&mut self, selection: &Selection, mut change: impl FnMut(&mut Note)) -> Selection {
        let notes = std::mem::take(&mut self.notes)
            .into_iter()
            .enumerate()
            .map(|(i, mut note)| {
                let selected = selection.contains(&i);
                if selected {
                    change(&mut note);
                }
                (note, selected)
            })
            .collect();
        self.rebuild(notes)
    }

    fn selected<'a>(&'a self, selection: &'a Selection) -> impl Iterator<Item = &'a Note> + Clone {
        selection.iter().filter_map(|i| self.notes.get(*i))
    }

    /// Adds notes and returns their selection.
    pub fn add_notes(&mut self, new: Vec<Note>) -> Selection {
        let old = std::mem::take(&mut self.notes).into_iter().map(|n| (n, false));
        self.rebuild(old.chain(new.into_iter().map(|n| (n, true))).collect())
    }

    pub fn remove_notes(&mut self, selection: &Selection) {
        let mut index = 0;
        self.notes.retain(|_| {
            index += 1;
            !selection.contains(&(index - 1))
        });
    }

    /// Moves notes together, stopping when the first of them reaches a limit.
    pub fn move_notes(&mut self, selection: &Selection, ticks: i64, keys: i32) -> Selection {
        let notes = self.selected(selection);
        let Some(first) = notes.clone().map(|n| n.start).min() else { return Selection::new() };
        let low = notes.clone().map(|n| n.key).min().unwrap_or(0);
        let high = notes.clone().map(|n| n.key).max().unwrap_or(127);
        let mut ticks = ticks.max(-i64::from(first));
        // Past the end of a loop, notes would never be heard.
        let last = notes.map(|n| n.start).max().unwrap_or(0);
        if self.loop_range.is_some() && last < self.end {
            ticks = ticks.min(i64::from(self.end - 1 - last));
        }
        let keys = keys.clamp(-i32::from(low), 127 - i32::from(high));
        self.change(selection, |note| {
            note.start = (i64::from(note.start) + ticks) as u32;
            note.key = (i32::from(note.key) + keys) as u8;
        })
    }

    pub fn resize_notes(&mut self, selection: &Selection, ticks: i64) -> Selection {
        self.change(selection, |note| {
            note.length = (i64::from(note.length) + ticks).clamp(1, i64::from(u32::MAX / 2)) as u32;
        })
    }

    /// Moves note starts to the nearest multiple of `grid`.
    pub fn quantise(&mut self, selection: &Selection, grid: u32) -> Selection {
        let grid = grid.max(1);
        let end = if self.loop_range.is_some() { self.end } else { u32::MAX };
        self.change(selection, |note| {
            let (below, above) = (note.start / grid * grid, note.start.div_ceil(grid) * grid);
            let up = above - note.start <= note.start - below && above < end;
            note.start = if up { above } else { below };
        })
    }

    pub fn set_velocities(&mut self, velocities: &BTreeMap<usize, u8>) {
        for (index, velocity) in velocities {
            if let Some(note) = self.notes.get_mut(*index) {
                note.velocity = (*velocity).clamp(1, 127);
            }
        }
    }

    /// Selected notes, moved so that the first starts at 0. Each carries its own
    /// instrument only if it already differed from its track's.
    pub fn copy_notes(&self, selection: &Selection) -> Vec<Note> {
        let notes = self.selected(selection);
        let first = notes.clone().map(|n| n.start).min().unwrap_or(0);
        notes.map(|note| Note { start: note.start - first, ..note.clone() }).collect()
    }

    /// Changes the instrument of the whole track, or from a tick up to the next change.
    pub fn set_instrument(&mut self, instrument: InstrumentId, program: u16, from: Option<u32>) {
        let change = ProgramChange { tick: from.unwrap_or(0), program, instrument: Some(instrument) };
        let next = match from {
            None => {
                self.programs.clear();
                u32::MAX
            }
            Some(tick) => {
                self.programs.retain(|p| p.tick != tick);
                self.programs.iter().map(|p| p.tick).find(|t| *t > tick).unwrap_or(u32::MAX)
            }
        };
        self.programs.push(change);
        self.programs.sort_by_key(|p| p.tick);
        for note in self.notes.iter_mut().filter(|n| (change.tick..next).contains(&n.start)) {
            note.instrument = None;
        }
    }

    pub fn value_at(&self, param: Param, tick: u32) -> Option<i32> {
        let lane = self.automation.get(&param)?;
        lane[..lane.partition_point(|p| p.tick <= tick)].last().map(|p| p.value)
    }

    /// Draws a stroke over a lane, replacing the points it passes.
    pub fn write_points(&mut self, param: Param, stroke: &BTreeMap<u32, i32>) {
        let Some((first, last)) = stroke.keys().next().zip(stroke.keys().next_back()) else { return };
        let lane = self.automation.entry(param).or_default();
        lane.retain(|p| !(first..=last).contains(&&p.tick));
        lane.extend(stroke.iter().map(|(tick, value)| Point { tick: *tick, value: *value }));
        lane.sort_by_key(|p| p.tick);
        lane.dedup_by(|next, previous| next.value == previous.value);
    }

    pub fn remove_point(&mut self, param: Param, tick: u32) {
        if let Some(lane) = self.automation.get_mut(&param) {
            lane.retain(|p| p.tick != tick);
        }
    }
}

impl Song {
    /// An empty eight-bar loop with one track.
    pub fn blank(name: String, driver: &DriverProfile, instrument: Option<InstrumentId>) -> Self {
        let end = u32::from(driver.ticks_per_quarter) * 4 * NEW_SONG_BARS;
        let mut track = Track::blank("Track 1".into(), instrument, 0, end, driver.new_track_volume());
        track.loop_range = Some(LoopRange { start: 0, end });
        Self {
            name,
            category: Category::Music,
            favourite: false,
            ticks_per_quarter: driver.ticks_per_quarter,
            tempo: vec![TempoPoint { tick: 0, bpm: 120.0 }],
            tracks: vec![track],
            bank: None,
            reverb: None,
            volume: 127,
            priority: 0,
            origin: None,
        }
    }

    /// Restores what the rest of the program relies on after any edit.
    pub(crate) fn normalise(&mut self) {
        self.tempo.sort_by_key(|t| t.tick);
        self.tempo.dedup_by_key(|t| t.tick);
        match self.tempo.first_mut() {
            Some(first) => first.tick = 0,
            None => self.tempo.push(TempoPoint { tick: 0, bpm: 120.0 }),
        }
        for track in &mut self.tracks {
            track.automation.retain(|_, lane| !lane.is_empty());
        }
    }

    pub fn tempo_at(&self, tick: u32) -> f64 {
        self.tempo[..self.tempo.partition_point(|t| t.tick <= tick)].last().map_or(120.0, |t| t.bpm)
    }

    pub fn write_tempo(&mut self, stroke: &BTreeMap<u32, f64>) {
        let Some((first, last)) = stroke.keys().next().zip(stroke.keys().next_back()) else { return };
        self.tempo.retain(|t| !(first..=last).contains(&&t.tick));
        self.tempo.extend(stroke.iter().map(|(tick, bpm)| TempoPoint { tick: *tick, bpm: *bpm }));
        self.tempo.sort_by_key(|t| t.tick);
        self.tempo.dedup_by(|next, previous| next.bpm == previous.bpm);
    }

    /// Sets where every track ends, keeping loops loops.
    pub fn set_length(&mut self, ticks: u32) {
        let ticks = ticks.max(1);
        for track in &mut self.tracks {
            track.end = ticks;
            if let Some(range) = &mut track.loop_range {
                range.end = ticks;
                range.start = range.start.min(ticks - 1);
            }
        }
    }

    /// Makes every track loop from `start` to the song's end, or play once.
    pub fn set_loop(&mut self, start: Option<u32>) {
        let end = self.end().max(1);
        for track in &mut self.tracks {
            track.end = end;
            track.loop_range = start.map(|start| LoopRange { start: start.min(end - 1), end });
        }
    }

    /// The loop, or lack of one, shared by all tracks. `None` if they differ.
    pub fn common_loop(&self) -> Option<Option<LoopRange>> {
        let first = self.tracks.first().and_then(|t| t.loop_range);
        self.tracks.iter().all(|t| t.loop_range == first).then_some(first)
    }

    pub fn add_track(&mut self, instrument: Option<InstrumentId>, program: u16, volume: i32) {
        let end = match self.end() {
            0 => u32::from(self.ticks_per_quarter) * 4 * NEW_SONG_BARS,
            end => end,
        };
        let mut track =
            Track::blank(format!("Track {}", self.tracks.len() + 1), instrument, program, end, volume);
        track.loop_range = self.tracks.first().and_then(|t| t.loop_range).map(|r| LoopRange { end, ..r });
        self.tracks.push(track);
    }
}

impl Project {
    /// The number the song's own bank gives an instrument, or 0 if it isn't there.
    pub fn program_of(&self, bank: Option<BankId>, instrument: InstrumentId) -> u16 {
        let programs = bank.and_then(|id| self.banks.get(&id)).map(|b| &b.programs);
        programs.and_then(|p| p.iter().find(|(_, id)| **id == instrument)).map_or(0, |(number, _)| *number)
    }

    /// Ways a song exceeds what the original console can play. These are advice:
    /// games themselves often rely on the console dropping notes.
    pub fn console_limits(&self, song: &Song) -> Vec<String> {
        let mut found = Vec::new();
        let driver = &self.driver;
        if song.tracks.len() > usize::from(driver.max_tracks) {
            found.push(format!("{} tracks; the console plays {}", song.tracks.len(), driver.max_tracks));
        }
        // Starts and ends of notes, per voice pool: samples, then the chip channels.
        let mut changes: [Vec<(u32, i32)>; 6] = Default::default();
        for track in &song.tracks {
            for note in &track.notes {
                let zone = track
                    .instrument_of(note)
                    .and_then(|id| self.instruments.get(&id))
                    .and_then(|i| i.zone(note.key, note.velocity));
                let Some(zone) = zone else { continue };
                let pool = match zone.source {
                    // On the SNES any voice can play noise too.
                    Source::Sample { .. } | Source::Hiss { .. } => 0,
                    Source::Square { sweep: Some(_), .. } => 1,
                    Source::Square { sweep: None, .. } => 2,
                    Source::Wave { .. } => 3,
                    Source::Noise { .. } => 4,
                    Source::Pulse { .. } => 5,
                };
                changes[pool].push((note.start, 1));
                changes[pool].push((note.start.saturating_add(note.length), -1));
            }
        }
        let names = ["sampled", "square 1", "square 2", "wave", "noise", "pulse"];
        let limits = [driver.max_sample_voices, 1, 1, 1, driver.max_noise_voices, driver.max_pulse_voices]
            .map(i32::from);
        for (pool, (name, mut changes)) in names.into_iter().zip(changes).enumerate() {
            // Ends sort before starts, so notes that merely touch don't overlap.
            changes.sort_unstable();
            let (mut now, mut most) = (0, 0);
            for (_, change) in changes {
                now += change;
                most = most.max(now);
            }
            let limit = limits[pool];
            if most > limit {
                found.push(format!("{most} {name} notes at once; the console plays {limit}"));
            }
        }
        found
    }
}

/// Notes on the clipboard, as text so they can be pasted between windows.
#[derive(Serialize, Deserialize)]
struct Clip {
    cartwright_notes: Vec<Note>,
    /// Consoles count time differently.
    #[serde(default = "gba_ticks")]
    ticks_per_quarter: u16,
}

/// Copies from before this was stored were all from GBA games.
fn gba_ticks() -> u16 {
    24
}

pub fn notes_to_text(notes: Vec<Note>, ticks_per_quarter: u16) -> String {
    serde_json::to_string(&Clip { cartwright_notes: notes, ticks_per_quarter }).unwrap_or_default()
}

/// The notes in the timing asked for, or `None` if the text isn't copied notes.
pub fn notes_from_text(text: &str, ticks_per_quarter: u16) -> Option<Vec<Note>> {
    let mut clip: Clip = serde_json::from_str(text).ok()?;
    let valid = |n: &Note| n.key < 128 && (1..128).contains(&n.velocity) && n.length > 0;
    let sane = |n: &Note| n.start < 1 << 28 && n.length < 1 << 28;
    if clip.ticks_per_quarter == 0 || !clip.cartwright_notes.iter().all(|n| valid(n) && sane(n)) {
        return None;
    }
    let (from, to) = (u64::from(clip.ticks_per_quarter), u64::from(ticks_per_quarter));
    let scale = |ticks: u32| ((u64::from(ticks) * to + from / 2) / from).min(1 << 28) as u32;
    for note in &mut clip.cartwright_notes {
        let end = scale(note.start + note.length);
        note.start = scale(note.start);
        note.length = end.saturating_sub(note.start).max(1);
    }
    Some(clip.cartwright_notes)
}
