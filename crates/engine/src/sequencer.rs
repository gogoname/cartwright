//! Follows a song's timeline: ticks, tempo and loops. What the events do is up to
//! each console's synth.

use std::sync::Arc;

use crate::sequence::{Event, Sequence};

pub(crate) const MAX_TRACKS: usize = 32;

#[derive(Clone, Copy, Default)]
struct Head {
    active: bool,
    cursor: usize,
    tick: u32,
    /// Whether the track has been round its loop, so settings carry over from its end.
    looped: bool,
}

pub(crate) struct Sequencer {
    pub sequence: Arc<Sequence>,
    heads: [Head; MAX_TRACKS],
    /// Next tempo change, the position it's compared with, and the tempo now.
    tempo_index: usize,
    tempo_tick: u32,
    tempo_looped: bool,
    pub bpm: f64,
    default_bpm: f64,
    /// Ticks played so far, counting loops.
    pub tick: u64,
}

impl Sequencer {
    pub fn new(sequence: Arc<Sequence>, default_bpm: f64) -> Self {
        let mut heads = [Head::default(); MAX_TRACKS];
        heads.iter_mut().take(sequence.tracks.len()).for_each(|head| head.active = true);
        let bpm = sequence.tempo.first().map_or(default_bpm, |t| t.1);
        Self {
            sequence,
            heads,
            tempo_index: 0,
            tempo_tick: 0,
            tempo_looped: false,
            bpm,
            default_bpm,
            tick: 0,
        }
    }

    pub fn track_count(&self) -> usize {
        self.sequence.tracks.len().min(MAX_TRACKS)
    }

    pub fn is_active(&self, track: usize) -> bool {
        self.heads[track].active
    }

    pub fn any_active(&self) -> bool {
        self.heads.iter().any(|head| head.active)
    }

    /// Call at the start of every tick, then take each track's events in turn.
    pub fn begin_tick(&mut self) {
        let sequence = &self.sequence;
        if let Some(range) = sequence.tempo_loop.filter(|range| self.tempo_tick >= range.end) {
            self.tempo_tick = range.start;
            self.tempo_looped = true;
            self.tempo_index = sequence.tempo.partition_point(|t| t.0 < range.start);
        }
        while let Some((_, bpm)) = sequence.tempo.get(self.tempo_index).filter(|t| t.0 <= self.tempo_tick) {
            self.bpm = *bpm;
            self.tempo_index += 1;
        }
        self.tempo_tick += 1;
    }

    /// The track's next event on this tick. After `None` the track has moved on to
    /// the next tick, so don't ask again until then.
    pub fn next_event(&mut self, track: usize) -> Option<Event> {
        let head = &mut self.heads[track];
        if !head.active {
            return None;
        }
        let track = &self.sequence.tracks[track];
        loop {
            if let Some((_, event)) = track.events.get(head.cursor).filter(|(tick, _)| *tick <= head.tick) {
                head.cursor += 1;
                return Some(*event);
            }
            match track.loop_range {
                // Loops are never empty, so this repeats at most once.
                Some(range) if head.tick >= range.end => {
                    head.tick = range.start;
                    head.looped = true;
                    head.cursor = track.events.partition_point(|(tick, _)| *tick < range.start);
                }
                None if head.tick >= track.end => {
                    head.active = false;
                    return None;
                }
                _ => {
                    head.tick += 1;
                    return None;
                }
            }
        }
    }

    pub fn end_tick(&mut self) {
        self.tick += 1;
    }

    /// Swaps in an edited version of the same song, and passes on every setting made
    /// before this point so that the synth can catch up.
    pub fn replace(
        &mut self,
        sequence: Arc<Sequence>,
        mut settings: impl FnMut(usize, u32, Event),
    ) -> Arc<Sequence> {
        for (index, (head, track)) in self.heads.iter_mut().zip(&sequence.tracks).enumerate() {
            let now = track.events.partition_point(|(tick, _)| *tick < head.tick);
            // After a loop, whatever was set at its end still applies.
            let first_pass = if head.looped { track.events.len() } else { now };
            let again = match track.loop_range.filter(|_| head.looped) {
                Some(range) => track.events.partition_point(|(tick, _)| *tick < range.start).min(now)..now,
                None => 0..0,
            };
            let later =
                track.events[again].iter().map(|(tick, event)| (track.end.saturating_add(*tick), event));
            for (when, event) in track.events[..first_pass].iter().map(|(t, e)| (*t, e)).chain(later) {
                let reached = track.loop_range.is_none_or(|range| when <= range.end || when >= track.end);
                if reached && !matches!(event, Event::Note { .. }) {
                    settings(index, when, *event);
                }
            }
            head.cursor = now;
        }
        let now = sequence.tempo.partition_point(|t| t.0 < self.tempo_tick);
        let current = match sequence.tempo_loop.filter(|_| self.tempo_looped) {
            // Likewise, a change late in the loop carries round.
            Some(range) if sequence.tempo[..now].last().is_none_or(|t| t.0 < range.start) => {
                sequence.tempo.iter().rfind(|t| t.0 < range.end)
            }
            _ => sequence.tempo[..now].last(),
        };
        self.bpm = current.or(sequence.tempo.first()).map_or(self.default_bpm, |t| t.1);
        self.tempo_index = now;
        std::mem::replace(&mut self.sequence, sequence)
    }
}
