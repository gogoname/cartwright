//! Standard MIDI files.

use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use cartwright_core::{
    BankId, Category, DriverProfile, InstrumentId, LoopRange, Note, Param, Point, ProgramChange, Project,
    Song, TempoPoint, Track,
};
use cartwright_engine::snes::slide_bends;
use midly::num::{u4, u7, u15, u24, u28};
use midly::{Format, Header, MetaMessage, MidiMessage, PitchBend, Smf, Timing, TrackEvent, TrackEventKind};

use crate::{Style, Volumes, preset};

/// Resolution commonly used by other software, per quarter note.
const RESOLUTION: u32 = 480;
/// Begins a text that marks our own files, so they can be read back exactly.
const SIGNATURE: &str = "Cartwright 1";
/// Marks settings that MIDI has no standard message for.
const PRIVATE: u8 = 0x43;
const LOOP_START: &str = "loopStart";
const LOOP_END: &str = "loopEnd";
/// More than this can't be played.
const MAX_TRACKS: usize = 32;
/// Drums, in most software. Used only when every other channel is taken.
const DRUM_CHANNEL: u8 = 9;

/// In the order they're numbered, so only ever add to the end.
const PRIVATE_PARAMS: [Param; 39] = [
    Param::LfoSpeed,
    Param::LfoDelay,
    Param::ModType,
    Param::EchoVolume,
    Param::EchoLength,
    Param::Priority,
    Param::KeyShift,
    Param::MasterVolume,
    Param::ModRange,
    Param::Sweep,
    Param::Portamento,
    Param::PortamentoKey,
    Param::PortamentoTime,
    Param::Legato,
    Param::Attack,
    Param::Decay,
    Param::Sustain,
    Param::Release,
    Param::LfoFade,
    Param::TremoloDepth,
    Param::TremoloSpeed,
    Param::TremoloDelay,
    Param::Surround,
    Param::EchoSend,
    Param::EchoLeft,
    Param::EchoRight,
    Param::EchoDelay,
    Param::EchoFeedback,
    Param::EchoFilter,
    Param::TremoloType,
    Param::PitchModulation,
    Param::Stall,
    Param::LfoPause,
    Param::TremoloPause,
    Param::SlideStep,
    Param::SlideLength,
    Param::SlideBack,
    Param::SlidePause,
    Param::SlideDelay,
];
/// Among those numbers, says that the track's pitch bends only repeat its slides.
const SLIDES_REPEATED: u8 = 127;

/// Settings up to 255 need a second message for their lowest bit.
fn is_wide(driver: &DriverProfile, param: Param) -> bool {
    driver.param(param).is_some_and(|s| s.max > 127)
}

/// Pans usually have the 128 places of MIDI, but some drivers have twice as many.
fn is_wide_pan(driver: &DriverProfile) -> bool {
    driver.param(Param::Pan).is_some_and(|s| s.max > 100)
}

/// Steps of MIDI's fine tuning, which has 8192 to a semitone, for one of the game's.
fn tuning_step(driver: &DriverProfile) -> i32 {
    8192 / driver.param(Param::Tune).map_or(64, |s| s.max + 1).max(1)
}

/// Lowest value of a pitch bend and how many there are.
fn bends(driver: &DriverProfile) -> (i32, i32) {
    driver.param(Param::PitchBend).map_or((-64, 128), |s| (s.min, (s.max - s.min + 1).max(1)))
}

/// Identifies the game, so that instrument numbers are trusted only for the same one.
fn game(project: &Project) -> &str {
    project.source.as_ref().and_then(|s| s.sha1.get(..12)).unwrap_or("none")
}

// ----- Export -----

/// Collects a track's events in any order, then writes them with delta times.
#[derive(Default)]
struct Events<'a> {
    list: Vec<(u32, u8, TrackEventKind<'a>)>,
}

impl<'a> Events<'a> {
    fn push(&mut self, tick: u32, order: u8, kind: TrackEventKind<'a>) {
        self.list.push((tick, order, kind));
    }

    fn meta(&mut self, tick: u32, order: u8, message: MetaMessage<'a>) {
        self.push(tick, order, TrackEventKind::Meta(message));
    }

    fn midi(&mut self, tick: u32, order: u8, channel: u8, message: MidiMessage) {
        self.push(tick, order, TrackEventKind::Midi { channel: u4::new(channel), message });
    }

    fn control(&mut self, tick: u32, order: u8, channel: u8, controller: u8, value: u8) {
        let message =
            MidiMessage::Controller { controller: u7::new(controller), value: u7::new(value & 127) };
        self.midi(tick, order, channel, message);
    }

    /// A registered (100, 101) or private (98, 99) parameter with a 14-bit value.
    fn parameter(
        &mut self,
        tick: u32,
        order: u8,
        channel: u8,
        registered: bool,
        number: (u8, u8),
        value: i32,
    ) {
        let value = value.clamp(0, 0x3FFF);
        let base = if registered { 100 } else { 98 };
        self.control(tick, order, channel, base + 1, number.0);
        self.control(tick, order, channel, base, number.1);
        self.control(tick, order, channel, 6, (value >> 7) as u8);
        self.control(tick, order, channel, 38, value as u8);
        // Deselect, so stray data messages can't change it.
        self.control(tick, order, channel, 101, 127);
        self.control(tick, order, channel, 100, 127);
    }

    fn finish(mut self, end: u32, scale: u32) -> Vec<TrackEvent<'a>> {
        self.list.sort_by_key(|(tick, order, _)| (*tick, *order));
        let end = self.list.last().map_or(end, |last| last.0.max(end));
        self.meta(end, u8::MAX, MetaMessage::EndOfTrack);
        let mut now = 0;
        self.list
            .into_iter()
            .map(|(tick, _, kind)| {
                let delta = (tick - now).saturating_mul(scale).min(0x0FFF_FFFF);
                now = tick;
                TrackEvent { delta: u28::new(delta), kind }
            })
            .collect()
    }
}

fn loop_markers<'a>(events: &mut Events<'a>, range: LoopRange) {
    events.meta(range.start, 0, MetaMessage::Marker(LOOP_START.as_bytes()));
    events.meta(range.end, 0, MetaMessage::Marker(LOOP_END.as_bytes()));
}

/// Repeats tracks that loop sooner than others, so that all last as long as the
/// longest. Returns the loop they then share.
fn write_out_loops(song: &Song) -> (Song, Option<LoopRange>) {
    let mut song = song.clone();
    let end = song.end();
    let looped = song.tracks.iter().filter_map(|t| t.loop_range).filter(|r| r.end > r.start);
    let Some(shared) = looped.max_by_key(|range| (range.end, range.end - range.start)) else {
        return (song, None);
    };
    for track in &mut song.tracks {
        let Some(range) = track.loop_range.take().filter(|range| range.end > range.start) else { continue };
        let length = range.end - range.start;
        let inside = |tick: u32| (range.start..range.end).contains(&tick);
        let notes: Vec<Note> = track.notes.iter().filter(|n| inside(n.start)).cloned().collect();
        let programs: Vec<ProgramChange> =
            track.programs.iter().filter(|p| inside(p.tick)).cloned().collect();
        let mut points: Vec<(Param, Vec<Point>)> = Vec::new();
        for (param, lane) in &track.automation {
            points.push((*param, lane.iter().filter(|p| inside(p.tick)).copied().collect()));
        }
        for shift in (1..).map(|pass| length.saturating_mul(pass)) {
            if range.start.saturating_add(shift) >= end {
                break;
            }
            let fits = |tick: u32| tick.checked_add(shift).filter(|tick| *tick < end);
            track
                .notes
                .extend(notes.iter().filter_map(|n| Some(Note { start: fits(n.start)?, ..n.clone() })));
            track
                .programs
                .extend(programs.iter().filter_map(|p| Some(ProgramChange { tick: fits(p.tick)?, ..*p })));
            for (param, points) in &points {
                let lane = track.automation.entry(*param).or_default();
                lane.extend(points.iter().filter_map(|p| Some(Point { tick: fits(p.tick)?, ..*p })));
            }
        }
        track.end = track.end.max(end);
    }
    (song, Some(shared))
}

/// How the volume of the whole song changes, from 0 to 127 where that's its loudest.
/// Other software has no such thing, so each track has to follow it.
fn whole_volume(project: &Project, song: &Song) -> Vec<Point> {
    let Some(spec) = project.driver.param(Param::MasterVolume) else { return Vec::new() };
    let lanes = song.tracks.iter().filter_map(|t| t.automation.get(&Param::MasterVolume));
    let mut points = vec![Point { tick: 0, value: spec.default }];
    points.extend(lanes.flatten());
    points.sort_by_key(|p| p.tick);
    // Only the last one on a tick counts.
    points.reverse();
    points.dedup_by_key(|p| p.tick);
    points.reverse();
    let loudest = points.iter().map(|p| p.value).max().unwrap_or(0).max(1);
    points.iter_mut().for_each(|p| p.value = p.value.max(0) * 127 / loudest);
    points.dedup_by_key(|p| p.value);
    if points.len() > 1 { points } else { Vec::new() }
}

pub fn export(project: &Project, song: &Song, style: Style) -> Result<Vec<u8>> {
    let quarter = u32::from(song.ticks_per_quarter.max(1));
    // Keep a whole number of steps per tick, so nothing is rounded.
    let scale = (RESOLUTION / quarter).max(1);
    let resolution = u16::try_from(quarter * scale).ok().filter(|r| *r < 0x8000);
    let resolution = resolution.context("the song's timing is too fine for MIDI")?;
    let kind = if style == Style::Exact { "exact" } else { "standard" };
    let signature = format!(
        "{SIGNATURE} driver={} game={} style={kind} volume={}",
        project.driver.id,
        game(project),
        song.volume
    );

    // One loop for all tracks if there is one, or each their own if exact.
    let written_out;
    let (song, common) = match (style, song.common_loop()) {
        (Style::Standard, None) => {
            written_out = write_out_loops(song);
            (&written_out.0, Some(written_out.1))
        }
        (_, common) => (song, common),
    };
    let mut conductor = Events::default();
    conductor.meta(0, 0, MetaMessage::TrackName(song.name.as_bytes()));
    conductor.meta(0, 1, MetaMessage::Text(signature.as_bytes()));
    conductor.meta(0, 1, MetaMessage::TimeSignature(4, 2, 24, 8));
    for point in &song.tempo {
        let micros = (60_000_000.0 / point.bpm.max(4.0)).round().min(f64::from(0x00FF_FFFF)) as u32;
        conductor.meta(point.tick, 2, MetaMessage::Tempo(u24::new(micros)));
    }
    if let Some(Some(range)) = common {
        loop_markers(&mut conductor, range);
    }
    let mut tracks = vec![conductor.finish(song.end(), scale)];
    let channels: Vec<u8> = (0..16).filter(|c| *c != DRUM_CHANNEL).chain([DRUM_CHANNEL]).collect();
    let whole = if style == Style::Standard { whole_volume(project, song) } else { Vec::new() };
    let volumes = Volumes::new(style, &project.driver);
    for (index, track) in song.tracks.iter().enumerate() {
        let channel = channels[index % 16];
        let mut events = export_track(project, song, track, channel, style);
        for point in whole.iter().filter(|p| p.tick == 0 || p.tick < track.end) {
            events.control(point.tick, 2, channel, 11, volumes.to_midi(point.value));
        }
        if let (None, Some(range)) = (common, track.loop_range) {
            loop_markers(&mut events, range);
        }
        tracks.push(events.finish(track.end, scale));
    }
    let header = Header::new(Format::Parallel, Timing::Metrical(u15::new(resolution)));
    let mut out = Vec::new();
    Smf { header, tracks }.write_std(&mut out).context("could not write the MIDI file")?;
    Ok(out)
}

fn export_track<'a>(
    project: &Project,
    song: &Song,
    track: &'a Track,
    channel: u8,
    style: Style,
) -> Events<'a> {
    let volumes = Volumes::new(style, &project.driver);
    let (lowest, bends) = bends(&project.driver);
    // Order on one tick: endings, settings, then notes with their instruments.
    const OFF: u8 = 1;
    const SETTING: u8 = 2;
    const NOTE: u8 = 3;
    let mut events = Events::default();
    events.meta(0, 0, MetaMessage::TrackName(track.name.as_bytes()));

    // These defaults differ between games and other software, so always state them.
    let slides = if style == Style::Standard && !track.automation.contains_key(&Param::PitchBend) {
        slide_bends(project, song, track)
    } else {
        Vec::new()
    };
    if let Some(furthest) = slides.iter().map(|p| p.value.abs()).max() {
        // In semitones.
        let range = ((furthest + 99) / 100).clamp(2, 127);
        events.parameter(0, SETTING, channel, true, (0, 0), range << 7);
        events.parameter(0, SETTING, channel, false, (PRIVATE, SLIDES_REPEATED), 0);
        for Point { tick, value } in &slides {
            let bend = (value * 0x2000 / (range * 100) + 0x2000).clamp(0, 0x3FFF);
            let bend = PitchBend(midly::num::u14::new(bend as u16));
            events.midi(*tick, SETTING, channel, MidiMessage::PitchBend { bend });
        }
    }
    let stated = [Param::Volume, Param::Pan, Param::BendRange].into_iter().filter_map(|param| {
        let starts = track.automation.get(&param).and_then(|lane| lane.first()).is_some_and(|p| p.tick == 0);
        let spec = project.driver.param(param).filter(|_| !starts)?;
        Some((param, Point { tick: 0, value: spec.default }))
    });
    let lanes = track.automation.iter().flat_map(|(param, lane)| lane.iter().map(|point| (*param, *point)));
    for (param, Point { tick, value }) in stated.chain(lanes) {
        match param {
            Param::BendRange if !slides.is_empty() => {}
            Param::Volume => {
                let (low, high) = project.driver.param(param).map_or((0, 127), |s| (s.min, s.max));
                let volume = if high > 127 { value >> 1 } else { (value - low) * 127 / (high - low).max(1) };
                // Other software has no volume for a whole song.
                let whole = if style == Style::Standard { i32::from(song.volume) } else { 127 };
                events.control(tick, SETTING, channel, 7, volumes.to_midi(volume * whole / 127));
                if high > 127 {
                    events.control(tick, SETTING, channel, 39, (value as u8 & 1) << 6);
                }
            }
            Param::Pan if is_wide_pan(&project.driver) => {
                let value = (value + 128).clamp(0, 255) as u8;
                events.control(tick, SETTING, channel, 10, value >> 1);
                events.control(tick, SETTING, channel, 42, (value & 1) << 6);
            }
            Param::Pan => events.control(tick, SETTING, channel, 10, (value + 64).clamp(0, 127) as u8),
            Param::Expression => events.control(tick, SETTING, channel, 11, volumes.to_midi(value)),
            Param::ModDepth if is_wide(&project.driver, param) => {
                let value = value.clamp(0, 255) as u8;
                events.control(tick, SETTING, channel, 1, value >> 1);
                events.control(tick, SETTING, channel, 33, (value & 1) << 6);
            }
            Param::ModDepth | Param::ModRange if style == Style::Standard => {
                let depth = track.value_at(Param::ModDepth, tick).unwrap_or(0);
                let range = track.value_at(Param::ModRange, tick).unwrap_or(1);
                events.control(tick, SETTING, channel, 1, (depth * range).clamp(0, 127) as u8);
            }
            Param::ModDepth => events.control(tick, SETTING, channel, 1, value.clamp(0, 127) as u8),
            Param::PitchBend => {
                let steps = (value - lowest).clamp(0, bends - 1) * 0x4000 / bends;
                let bend = PitchBend(midly::num::u14::new(steps as u16));
                events.midi(tick, SETTING, channel, MidiMessage::PitchBend { bend });
            }
            Param::BendRange => events.parameter(tick, SETTING, channel, true, (0, 0), value << 7),
            Param::Tune => {
                let value = value * tuning_step(&project.driver) + 0x2000;
                events.parameter(tick, SETTING, channel, true, (0, 1), value);
            }
            _ => {
                if param == Param::KeyShift {
                    events.parameter(tick, SETTING, channel, true, (0, 2), (value + 64).clamp(0, 127) << 7);
                }
                if let Some(number) = PRIVATE_PARAMS.iter().position(|p| *p == param) {
                    let number = (PRIVATE, number as u8);
                    events.parameter(tick, SETTING, channel, false, number, value + 0x2000);
                }
            }
        }
    }

    let mut current = None;
    // Notes before any instrument is chosen are silent here, but wouldn't be elsewhere.
    let notes: Vec<(&Note, InstrumentId)> =
        track.notes.iter().filter_map(|note| Some((note, track.instrument_of(note)?))).collect();
    for (index, (note, instrument)) in notes.iter().enumerate() {
        if current != Some(*instrument)
            && let Some((bank, program)) = preset(*instrument)
        {
            events.control(note.start, NOTE, channel, 0, bank);
            events.control(note.start, NOTE, channel, 32, 0);
            let message = MidiMessage::ProgramChange { program: u7::new(program) };
            events.midi(note.start, NOTE, channel, message);
            current = Some(*instrument);
        }
        // MIDI can't tell apart two notes on one key, so the first ends early.
        let mut end = note.start.saturating_add(note.length.max(1));
        for (next, _) in &notes[index + 1..] {
            if next.start >= end {
                break;
            }
            if next.key == note.key {
                end = next.start;
                break;
            }
        }
        if end == note.start {
            continue; // Two identical notes.
        }
        let key = u7::new(note.key & 127);
        let vel = u7::new(volumes.to_midi(note.velocity.into()).max(1));
        events.midi(note.start, NOTE, channel, MidiMessage::NoteOn { key, vel });
        events.midi(end, OFF, channel, MidiMessage::NoteOff { key, vel: u7::new(64) });
    }
    events
}

// ----- Import -----

pub struct Imported {
    pub song: Song,
    /// Things the user should know, such as what could not be kept.
    pub remarks: Vec<String>,
}

/// What a file says about itself if it came from here.
struct Ours {
    same_driver: bool,
    same_game: bool,
    style: Style,
    volume: u8,
}

impl Ours {
    fn parse(text: &str, project: &Project) -> Option<Self> {
        let fields = text.strip_prefix(SIGNATURE)?;
        let has = |name: &str, value: &str| fields.split_whitespace().any(|f| f == format!("{name}={value}"));
        Some(Self {
            same_driver: has("driver", &project.driver.id),
            same_game: has("game", game(project)),
            style: if has("style", "exact") { Style::Exact } else { Style::Standard },
            volume: fields
                .split_whitespace()
                .find_map(|f| f.strip_prefix("volume=")?.parse().ok())
                .map_or(127, |v: u8| v.min(127)),
        })
    }
}

/// Reads a MIDI file as a song for `project`. Files from elsewhere have no idea of
/// the game's instruments, so theirs are matched by number in `bank`, or replaced
/// with `fallback`.
pub fn import(
    bytes: &[u8],
    project: &Project,
    name: &str,
    bank: Option<BankId>,
    fallback: Option<InstrumentId>,
) -> Result<Imported> {
    // The library overflows on this one impossible timing.
    let header = bytes.windows(4).take(64).position(|id| id == b"MThd");
    ensure!(
        header.and_then(|at| bytes.get(at + 12)) != Some(&0x80),
        "this MIDI file is damaged: its timing makes no sense"
    );
    let smf = Smf::parse(bytes).context("this is not a MIDI file, or it is damaged")?;
    let driver = &project.driver;
    let quarter = u32::from(driver.ticks_per_quarter.max(1));
    let resolution = match smf.header.timing {
        Timing::Metrical(ticks) => f64::from(ticks.as_int()),
        // Counts parts of a second; at the default tempo a quarter note is half of one.
        Timing::Timecode(rate, parts) => f64::from(rate.as_f32()) * f64::from(parts) / 2.0,
    };
    ensure!(resolution > 0.0, "this MIDI file has no timing");
    let scaled = |tick: u64| tick as f64 * f64::from(quarter) / resolution;
    let round = |tick: u64| scaled(tick).round().min(f64::from(u32::MAX / 4)) as u32;

    let texts = smf.tracks.iter().flatten().filter_map(|event| match event.kind {
        TrackEventKind::Meta(MetaMessage::Text(text)) => Some(String::from_utf8_lossy(text)),
        _ => None,
    });
    let ours = texts.filter_map(|text| Ours::parse(&text, project)).next();
    let mut reader = Reader {
        project,
        volumes: Volumes::new(ours.as_ref().map_or(Style::Standard, |o| o.style), driver),
        private: ours.as_ref().is_some_and(|o| o.same_driver),
        exact: ours.as_ref().is_some_and(|o| o.same_game),
        bank,
        fallback,
        guessed: false,
    };

    let mut tempo: BTreeMap<u32, f64> = BTreeMap::new();
    let mut tracks: Vec<(Track, Option<LoopRange>)> = Vec::new();
    let mut song_name = None;
    let mut shared_loop = Loop::default();
    let mut moved = 0usize;
    let single = smf.header.format == Format::SingleTrack;
    for (index, events) in smf.tracks.iter().enumerate() {
        let mut now = 0u64;
        let mut title = None;
        let mut own_loop = Loop::default();
        let mut channels: BTreeMap<u8, Channel> = BTreeMap::new();
        for event in events {
            now += u64::from(event.delta.as_int());
            let tick = round(now);
            match event.kind {
                TrackEventKind::Meta(MetaMessage::Tempo(micros)) => {
                    let bpm = 60_000_000.0 / f64::from(micros.as_int().max(1));
                    // Undo the rounding to whole microseconds.
                    tempo.insert(tick, (bpm * 100.0).round() / 100.0);
                }
                TrackEventKind::Meta(MetaMessage::TrackName(text)) if title.is_none() => {
                    title = Some(String::from_utf8_lossy(text).trim().to_owned()).filter(|t| !t.is_empty());
                }
                TrackEventKind::Meta(MetaMessage::Marker(text) | MetaMessage::Text(text)) => {
                    own_loop.read(&String::from_utf8_lossy(text), tick);
                }
                TrackEventKind::Midi { channel, message } => {
                    if matches!(message, MidiMessage::NoteOn { vel, .. } if vel.as_int() > 0)
                        && (scaled(now) - f64::from(tick)).abs() > 0.01
                    {
                        moved += 1;
                    }
                    let state =
                        channels.entry(channel.as_int()).or_insert_with(|| Channel::new(channel.as_int()));
                    reader.message(state, tick, message);
                }
                _ => {}
            }
        }
        let end = round(now);
        // Tracks still empty are kept if someone put them there on purpose.
        channels.retain(|_, c| ours.is_some() || !c.notes.is_empty() || !c.held.is_empty());
        let general = channels.is_empty() || (single && index == 0);
        if general || ours.is_none() {
            // Only our own files loop tracks separately.
            shared_loop.merge(&own_loop);
        }
        if general {
            song_name = song_name.or(title.clone());
        }
        let several = channels.len() > 1;
        for (number, channel) in channels {
            let name = match &title {
                Some(title) if !several => title.clone(),
                _ => format!("Channel {}", number + 1),
            };
            let own = own_loop.range().filter(|_| ours.is_some());
            tracks.push((channel.finish(driver, name, end), own));
        }
    }
    ensure!(!tracks.is_empty(), "this MIDI file has no notes");

    let mut remarks = Vec::new();
    if tracks.len() > MAX_TRACKS {
        remarks.push(format!("Only the first {MAX_TRACKS} of {} tracks were kept.", tracks.len()));
        tracks.truncate(MAX_TRACKS);
    }
    if moved > 0 {
        remarks.push(format!(
            "{moved} notes were moved slightly to fit the console's timing of {quarter} steps per beat."
        ));
    }
    if reader.guessed {
        remarks.push(
            "The file doesn't use this game's instruments, so some were chosen for you. Click a track's name to change its instrument."
                .into(),
        );
    }

    let shared = shared_loop.range();
    let longest = tracks.iter().map(|(track, _)| track.end).max().unwrap_or(1);
    let tracks = tracks
        .into_iter()
        .map(|(mut track, own)| {
            track.loop_range = own.or(shared);
            for change in &mut track.programs {
                change.program = change.instrument.map_or(0, |id| project.program_of(bank, id));
            }
            track.end = match track.loop_range {
                Some(range) => range.end,
                None if ours.is_some() => track.end,
                None => longest,
            };
            track
        })
        .collect();
    tempo.entry(0).or_insert(120.0);
    let mut tempo: Vec<TempoPoint> = tempo.into_iter().map(|(tick, bpm)| TempoPoint { tick, bpm }).collect();
    tempo.dedup_by(|next, previous| next.bpm == previous.bpm);
    let song = Song {
        name: song_name.unwrap_or_else(|| name.to_owned()),
        category: Category::Music,
        favourite: false,
        ticks_per_quarter: driver.ticks_per_quarter,
        tempo,
        tracks,
        bank,
        reverb: None,
        // Otherwise it's already in the tracks' own volumes.
        volume: ours.filter(|o| o.style == Style::Exact).map_or(127, |o| o.volume),
        priority: 0,
        origin: None,
    };
    Ok(Imported { song, remarks })
}

#[derive(Default)]
struct Loop {
    start: Option<u32>,
    end: Option<u32>,
}

impl Loop {
    fn read(&mut self, text: &str, tick: u32) {
        let text: String = text.chars().filter(|c| !c.is_whitespace() && *c != '_').collect();
        match text.to_ascii_lowercase().as_str() {
            "loopstart" | "[" => self.start = Some(tick),
            "loopend" | "]" => self.end = Some(tick),
            _ => {}
        }
    }

    fn merge(&mut self, other: &Self) {
        self.start = self.start.or(other.start);
        self.end = self.end.or(other.end);
    }

    fn range(&self) -> Option<LoopRange> {
        let range = LoopRange { start: self.start?, end: self.end? };
        (range.end > range.start).then_some(range)
    }
}

struct Channel {
    number: u8,
    bank: u8,
    program: Option<u8>,
    volume: f64,
    expression: f64,
    /// Vibrato depth and pan as last sent, without their lowest bits.
    depth: u8,
    pan: u8,
    slides_repeated: bool,
    pedal: bool,
    /// Selected parameter: registered or private, then its number.
    parameter: Option<(bool, u8, u8)>,
    data: (u8, u8),
    /// Sounding notes: key, start, velocity, instrument, and whether only the pedal
    /// still holds them.
    held: Vec<(u8, u32, u8, Option<InstrumentId>, bool)>,
    notes: Vec<Note>,
    automation: BTreeMap<Param, BTreeMap<u32, i32>>,
}

impl Channel {
    fn new(number: u8) -> Self {
        Self {
            number,
            bank: 0,
            program: None,
            volume: 100.0,
            expression: 127.0,
            depth: 0,
            pan: 64,
            slides_repeated: false,
            pedal: false,
            parameter: None,
            data: (0, 0),
            held: Vec::new(),
            notes: Vec::new(),
            automation: BTreeMap::new(),
        }
    }

    fn set(&mut self, param: Param, tick: u32, value: i32) {
        self.automation.entry(param).or_default().insert(tick, value);
    }

    fn release(&mut self, tick: u32, done: impl Fn(&(u8, u32, u8, Option<InstrumentId>, bool)) -> bool) {
        for (key, start, velocity, instrument, _) in self.held.extract_if(.., |held| done(held)) {
            self.notes.push(Note {
                start,
                length: tick.saturating_sub(start).max(1),
                key,
                velocity,
                instrument,
            });
        }
    }

    fn finish(mut self, driver: &DriverProfile, name: String, end: u32) -> Track {
        self.release(end, |_| true);
        if self.slides_repeated {
            self.automation.retain(|param, _| !matches!(param, Param::PitchBend | Param::BendRange));
        }
        self.notes.sort_by_key(|n| (n.start, n.key));
        let mut track = Track { name, ..Default::default() };
        // The first note on each tick decides the track's instrument.
        for note in &self.notes {
            if note.instrument != track.programs.last().and_then(|p| p.instrument) {
                match track.programs.last() {
                    Some(last) if last.tick == note.start => {}
                    _ => {
                        let tick = if track.programs.is_empty() { 0 } else { note.start };
                        track.programs.push(ProgramChange { tick, program: 0, instrument: note.instrument });
                    }
                }
            }
        }
        for mut note in self.notes {
            if note.instrument == track.instrument_at(note.start) {
                note.instrument = None;
            }
            track.end = track.end.max(note.start + note.length);
            track.notes.push(note);
        }
        track.end = track.end.max(end);
        self.automation.entry(Param::Volume).or_default().entry(0).or_insert_with(|| {
            let volume = Volumes::new(Style::Standard, driver).to_game(100.0);
            volume * driver.param(Param::Volume).map_or(127, |s| s.max) / 127
        });
        for (param, lane) in self.automation {
            let Some(spec) = driver.param(param) else { continue };
            let mut value = spec.default;
            let points = lane.into_iter().filter_map(|(tick, next)| {
                let next = next.clamp(spec.min, spec.max);
                (std::mem::replace(&mut value, next) != next).then_some(Point { tick, value: next })
            });
            let points: Vec<Point> = points.collect();
            if !points.is_empty() {
                track.automation.insert(param, points);
            }
        }
        track
    }
}

struct Reader<'a> {
    project: &'a Project,
    volumes: Volumes,
    /// The file uses this driver's private settings.
    private: bool,
    /// The file's instrument numbers are this project's own.
    exact: bool,
    bank: Option<BankId>,
    fallback: Option<InstrumentId>,
    guessed: bool,
}

impl Reader<'_> {
    fn instrument(&mut self, channel: &Channel) -> Option<InstrumentId> {
        let instruments = &self.project.instruments;
        if self.exact {
            let id = InstrumentId(u32::from(channel.bank) * 128 + u32::from(channel.program?));
            if instruments.contains_key(&id) {
                return Some(id);
            }
        }
        self.guessed = true;
        let bank = self.bank.and_then(|id| self.project.banks.get(&id));
        let drums = |id: &InstrumentId| instruments.get(id).is_some_and(|i| i.is_drum_kit());
        let own = || bank.into_iter().flat_map(|b| b.programs.values());
        if channel.number == DRUM_CHANNEL {
            return own().chain(instruments.keys()).find(|id| drums(id)).copied().or(self.fallback);
        }
        let numbered = bank.and_then(|b| b.programs.get(&channel.program?.into()));
        numbered.filter(|id| !drums(id)).copied().or(self.fallback)
    }

    fn message(&mut self, channel: &mut Channel, tick: u32, message: MidiMessage) {
        match message {
            MidiMessage::NoteOn { key, vel } if vel.as_int() > 0 => {
                let key = key.as_int();
                channel.release(tick, |held| held.0 == key);
                let velocity = self.volumes.to_game(vel.as_int().into()).clamp(1, 127) as u8;
                let instrument = self.instrument(channel);
                channel.held.push((key, tick, velocity, instrument, false));
            }
            MidiMessage::NoteOn { key, .. } | MidiMessage::NoteOff { key, .. } => {
                let key = key.as_int();
                if channel.pedal {
                    channel.held.iter_mut().filter(|held| held.0 == key).for_each(|held| held.4 = true);
                } else {
                    channel.release(tick, |held| held.0 == key);
                }
            }
            MidiMessage::ProgramChange { program } => channel.program = Some(program.as_int()),
            MidiMessage::PitchBend { bend } => {
                let (lowest, count) = bends(&self.project.driver);
                let steps = f64::from(bend.0.as_int()) * f64::from(count) / 16_384.0;
                channel.set(Param::PitchBend, tick, steps.round() as i32 + lowest);
            }
            MidiMessage::Controller { controller, value } => {
                self.control(channel, tick, controller.as_int(), value.as_int());
            }
            _ => {}
        }
    }

    fn control(&mut self, channel: &mut Channel, tick: u32, controller: u8, value: u8) {
        match controller {
            0 => channel.bank = value,
            1 => {
                channel.depth = value;
                let wide = is_wide(&self.project.driver, Param::ModDepth);
                channel.set(Param::ModDepth, tick, i32::from(value) << u8::from(wide));
            }
            33 if self.private && is_wide(&self.project.driver, Param::ModDepth) => {
                let value = i32::from(channel.depth) << 1 | i32::from(value >> 6);
                channel.set(Param::ModDepth, tick, value);
            }
            39 if self.private && is_wide(&self.project.driver, Param::Volume) => {
                channel.set(Param::Volume, tick, (channel.volume as i32) << 1 | i32::from(value >> 6));
            }
            11 if self.project.driver.param(Param::Expression).is_some() => {
                let expression = self.volumes.to_game(value.into());
                channel.set(Param::Expression, tick, expression);
            }
            // Files from here say this again as the volume of the whole song.
            11 if self.private && self.project.driver.param(Param::MasterVolume).is_some() => {}
            7 | 11 => {
                *(if controller == 7 { &mut channel.volume } else { &mut channel.expression }) = value.into();
                let volume = self.volumes.to_game(channel.volume * channel.expression / 127.0);
                let (low, high) =
                    self.project.driver.param(Param::Volume).map_or((0, 127), |s| (s.min, s.max));
                channel.set(Param::Volume, tick, low + volume * (high - low) / 127);
            }
            10 if is_wide_pan(&self.project.driver) => {
                channel.pan = value;
                channel.set(Param::Pan, tick, i32::from(value) * 2 - 128);
            }
            42 if self.private && is_wide_pan(&self.project.driver) => {
                channel.set(Param::Pan, tick, i32::from(channel.pan) * 2 + i32::from(value >> 6) - 128);
            }
            10 => channel.set(Param::Pan, tick, i32::from(value) - 64),
            64 => {
                channel.pedal = value >= 64;
                if !channel.pedal {
                    channel.release(tick, |held| held.4);
                }
            }
            98..=101 => {
                let registered = controller >= 100;
                let (_, high, low) =
                    channel.parameter.filter(|p| p.0 == registered).unwrap_or((registered, 127, 127));
                channel.parameter = Some(if controller % 2 == 1 {
                    (registered, value, low)
                } else {
                    (registered, high, value)
                });
                channel.data = (0, 0);
            }
            6 | 38 => {
                if controller == 6 {
                    channel.data = (value, 0);
                } else {
                    channel.data.1 = value;
                }
                let data = i32::from(channel.data.0) << 7 | i32::from(channel.data.1);
                match channel.parameter {
                    Some((true, 0, 0)) => channel.set(Param::BendRange, tick, data >> 7),
                    Some((true, 0, 1)) => {
                        let step = tuning_step(&self.project.driver);
                        channel.set(Param::Tune, tick, (data - 0x2000).div_euclid(step));
                    }
                    Some((true, 0, 2)) => channel.set(Param::KeyShift, tick, (data >> 7) - 64),
                    Some((false, PRIVATE, SLIDES_REPEATED)) if self.private => channel.slides_repeated = true,
                    Some((false, PRIVATE, number)) if self.private => {
                        if let Some(&param) = PRIVATE_PARAMS.get(usize::from(number)) {
                            channel.set(param, tick, data - 0x2000);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}
