use cartwright_core::{DriverProfile, LoopRange, Param, ParamSpec, Project, Song};

use crate::SoundBank;

/// One song flattened into event lists for the audio thread.
pub struct Sequence {
    pub(crate) tracks: Vec<TrackEvents>,
    /// Tick and beats per minute.
    pub(crate) tempo: Vec<(u32, f64)>,
    /// Tempo changes repeat with the longest track.
    pub(crate) tempo_loop: Option<LoopRange>,
    /// Starting value of each parameter.
    pub(crate) defaults: Vec<ParamSpec>,
    pub(crate) reverb: u8,
    pub(crate) priority: u8,
    pub(crate) volume: u8,
    pub(crate) ticks_per_quarter: u16,
}

pub(crate) struct TrackEvents {
    /// Sorted by tick; on one tick, settings come before notes.
    pub events: Vec<(u32, Event)>,
    pub loop_range: Option<LoopRange>,
    pub end: u32,
}

impl TrackEvents {
    /// Notes that began before `tick`, counting loops, and still sound at it, with
    /// the tick each began. Their instruments are filled in.
    pub fn sounding_at(&self, tick: u64) -> impl Iterator<Item = (u64, Event)> {
        // The current pass of the track, and the one before if it has looped. For
        // each: the notes in it, and how much later they play than written.
        let end = u64::from(self.end);
        let mut passes = [None, None];
        match self.loop_range {
            Some(range) if tick >= u64::from(range.end) => {
                let length = u64::from(range.end - range.start);
                let done = (tick - u64::from(range.start)) / length;
                let start = if done > 1 { range.start } else { 0 };
                passes = [
                    Some((start..range.end, (done - 1) * length)),
                    Some((range.start..range.end, done * length)),
                ];
            }
            Some(_) => passes[1] = Some((0..u32::MAX, 0)),
            None if tick < end => passes[1] = Some((0..u32::MAX, 0)),
            None => {}
        }
        passes.into_iter().flatten().flat_map(move |(part, shift)| {
            // Carried over from the end of the loop, unless set again since.
            let mut current = if shift > 0 { self.instrument_before(part.end) } else { None };
            self.events.iter().filter_map(move |(at, event)| {
                if *at >= part.end || (*at < part.start && shift > 0) {
                    return None;
                }
                match *event {
                    Event::Instrument(instrument) => current = instrument,
                    Event::Note { length, key, velocity, instrument } => {
                        let start = u64::from(*at) + shift;
                        if start < tick && start + u64::from(length) > tick {
                            let instrument = instrument.or(current);
                            return Some((start, Event::Note { length, key, velocity, instrument }));
                        }
                    }
                    Event::Param(..) | Event::Glide(..) => {}
                }
                None
            })
        })
    }

    fn instrument_before(&self, tick: u32) -> Option<u32> {
        let mut events = self.events.iter().rev().filter(|(at, _)| *at < tick);
        events.find_map(|(_, event)| match event {
            Event::Instrument(instrument) => Some(*instrument),
            _ => None,
        })?
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Event {
    Instrument(Option<u32>),
    Param(Param, i32),
    /// The setting moves evenly to this value over the tick that follows.
    Glide(Param, i32),
    Note {
        length: u32,
        key: u8,
        velocity: u8,
        instrument: Option<u32>,
    },
}

impl Sequence {
    pub fn new(project: &Project, song: &Song, bank: &SoundBank) -> Self {
        let glides = project.driver.id == "nspc";
        let tracks = song
            .tracks
            .iter()
            .map(|track| {
                let mut events = Vec::new();
                for change in &track.programs {
                    let index = change.instrument.and_then(|id| bank.index(id));
                    events.push((change.tick, Event::Instrument(index)));
                }
                let stalled = track.automation.get(&Param::Stall).map_or(&[][..], Vec::as_slice);
                let stalls = |tick| stalled.binary_search_by_key(&tick, |p| p.tick).is_ok();
                for (param, lane) in &track.automation {
                    // This has to be known before the tick begins.
                    let early = u32::from(*param == Param::Stall);
                    let sent = lane.iter().filter(|p| p.tick >= early);
                    events.extend(sent.map(|p| (p.tick - early, Event::Param(*param, p.value))));
                    if glides && matches!(param, Param::Pan | Param::PitchBend) {
                        // Changes on every tick are one movement, unless a note begins.
                        let begins = |tick| track.notes.binary_search_by_key(&tick, |n| n.start).is_ok();
                        let steps = lane.windows(2).filter(|w| *param == Param::Pan || !begins(w[1].tick));
                        for (from, to) in steps.map(|w| (w[0].tick, w[1])) {
                            // While a slide stalls, the driver goes through the same step twice.
                            let stalls = *param == Param::PitchBend && stalls(from + 1);
                            let length = if stalls { 2 } else { 1 };
                            if to.tick == from + length {
                                events.extend((from..to.tick).map(|t| (t, Event::Glide(*param, to.value))));
                            }
                        }
                    }
                }
                for note in &track.notes {
                    let instrument = note.instrument.and_then(|id| bank.index(id));
                    let (length, key, velocity) = (note.length.max(1), note.key, note.velocity);
                    events.push((note.start, Event::Note { length, key, velocity, instrument }));
                }
                events.sort_by_key(|(tick, event)| (*tick, matches!(event, Event::Note { .. })));
                let loop_range = track.loop_range.filter(|range| range.end > range.start);
                TrackEvents { events, loop_range, end: track.end }
            })
            .collect();
        let longest = song.tracks.iter().max_by_key(|t| t.end);
        Self {
            tracks,
            tempo_loop: longest.and_then(|t| t.loop_range).filter(|range| range.end > range.start),
            tempo: song.tempo.iter().map(|t| (t.tick, t.bpm.clamp(1.0, 1000.0))).collect(),
            defaults: project.driver.params.clone(),
            reverb: song.reverb.unwrap_or(project.driver.default_reverb),
            priority: song.priority,
            volume: song.volume,
            ticks_per_quarter: song.ticks_per_quarter.max(1),
        }
    }

    /// An empty song whose only track is ready for notes played by hand.
    pub(crate) fn for_preview(driver: &DriverProfile) -> Self {
        let events = vec![(0, Event::Param(Param::Volume, driver.new_track_volume()))];
        Self {
            tracks: vec![TrackEvents { events, loop_range: None, end: 0 }],
            tempo: Vec::new(),
            tempo_loop: None,
            defaults: driver.params.clone(),
            reverb: 0,
            priority: 0,
            volume: 127,
            ticks_per_quarter: 24,
        }
    }

    pub fn has_loop(&self) -> bool {
        self.tracks.iter().any(|t| t.loop_range.is_some())
    }

    /// Tick by which every track has ended or played its loop `loops` times.
    pub(crate) fn end_after(&self, loops: u32) -> u64 {
        let end = |track: &TrackEvents| match track.loop_range {
            Some(range) => {
                u64::from(range.start) + u64::from(range.end - range.start) * u64::from(loops.max(1))
            }
            None => u64::from(track.end),
        };
        self.tracks.iter().map(end).max().unwrap_or(0)
    }
}
