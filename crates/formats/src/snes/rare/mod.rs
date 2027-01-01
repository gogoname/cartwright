//! Rare's SNES sound driver, as in Donkey Kong Country.
//!
//! The game keeps one driver, a list of samples, and the songs. Each song has a list
//! of the samples it needs, which are loaded along with some that are always there.

mod bank;
mod sequence;

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use cartwright_core::{
    BankId, Category, DriverProfile, Param, ParamSpec, Point, Project, SnesTables, Song, SongId, SongOrigin,
    TempoPoint,
};

use super::Mapping;
use super::upload::Memory;
use crate::parsed::{self, ParsedNote, ParsedTrack};
use crate::rom::Reader;
use crate::{Candidate, Progress, RomImage, SoundDriver, System};
use bank::{Program, Usage};
use sequence::{Note, Voice};

const VOICES: usize = 8;
/// Where the driver goes in the chip's memory. Its first part isn't code: it holds
/// where the song's samples are, and is filled in later.
pub(crate) const DRIVER: u16 = 0x04E8;
pub(crate) const ENTRY: u16 = 0x05E8;
pub(crate) const COMMANDS: u16 = 0x1014;
/// The chip's pitches, from one that is never used.
pub(crate) const FIRST_PITCH: u16 = 0x11E6;
/// The end of the driver, where the song goes. That begins with where each voice
/// starts, and two tempos.
pub(crate) const SONG: u16 = 0x12A0;
const DRIVER_LENGTH: u16 = 0x0D7B;
const SONG_HEADER: u16 = 18;
/// Where the driver handles each of its commands, which tells that it's this version.
pub(crate) const HANDLERS: [u16; 49] = [
    0x0A6E, 0x0ABA, 0x0AE3, 0x0B14, 0x0B29, 0x0B5E, 0x0BA4, 0x0BC9, 0x0BD5, 0x0C09, 0x0C40, 0x0C56, 0x0C6B,
    0x0C78, 0x0CA5, 0x0CB1, 0x0CDF, 0x0CF9, 0x0D32, 0x0D45, 0x0D59, 0x0D71, 0x0DA0, 0x0DBB, 0x0DD8, 0x0DF8,
    0x0E12, 0x0E2A, 0x0E3A, 0x0E3E, 0x0E42, 0x0E46, 0x0E4A, 0x0E70, 0x0E74, 0x0E78, 0x0E7C, 0x0E80, 0x0EA7,
    0x0EDC, 0x0F0E, 0x0F4D, 0x0F60, 0x0F72, 0x0F82, 0x0F92, 0x0FAC, 0x0FBE, 0x0FF8,
];
/// Stands for the parts of the game's code that are addresses.
pub(crate) const ANY: u16 = 0x100;
/// The game's code that finds a song, the samples that are always loaded, those for
/// one song, and the place of a sample.
pub(crate) const FIND_SONG: [u16; 12] = [0x0A, 0x18, 0x65, 0x4C, 0xAA, 0xBF, ANY, ANY, ANY, 0x85, 0x4C, 0xBF];
pub(crate) const FIND_SHARED: [u16; 12] =
    [0xC2, 0x30, 0xA9, ANY, ANY, 0x85, 0x12, 0xA9, ANY, 0x00, 0x85, 0x14];
pub(crate) const FIND_LIST: [u16; 10] = [0xC2, 0x30, 0x0A, 0xAA, 0xBF, ANY, ANY, ANY, 0x85, 0x12];
pub(crate) const FIND_SAMPLE: [u16; 11] = [0x0A, 0x18, 0x77, 0x12, 0xAA, 0xBF, ANY, ANY, ANY, 0x85, 0x4C];
const MAX_SONGS: u32 = 256;
const MAX_SAMPLES: usize = 256;
const MAIN_VOLUME: i32 = 0x3C;
const ECHO_DELAY: i32 = 4;
const OUTPUT_RATE: u32 = 32_000;
/// The furthest to each side.
const MAX_PAN: i32 = 127;

pub struct Rare;

/// Where everything is in the ROM.
struct Game {
    mapping: Mapping,
    driver: u32,
    songs: Vec<u32>,
    shared: u32,
    /// Positions of each song's list of samples, in this bank.
    lists: u32,
    list_bank: u8,
    samples: u32,
}

struct SampleData {
    data: u32,
    length: u16,
    /// Where it loops, from the start.
    turn: u16,
}

/// The address in code like this, if the game has it.
fn address_in(rom: Reader, code: &[u16]) -> Option<(u8, u16)> {
    let same = |(byte, wanted): (&u8, &u16)| *wanted == ANY || u16::from(*byte) == *wanted;
    let found = rom.0.windows(code.len()).find(|bytes| bytes.iter().zip(code).all(same))?;
    let parts: Vec<u8> = found.iter().zip(code).filter(|(_, c)| **c == ANY).map(|(byte, _)| *byte).collect();
    let &[low, high, bank] = &parts[..] else { return None };
    Some((bank, u16::from_le_bytes([low, high])))
}

impl Game {
    fn find(rom: Reader, mapping: Mapping) -> Option<Self> {
        let handlers = HANDLERS.map(u16::to_le_bytes).concat();
        let place = rom.0.windows(handlers.len()).position(|bytes| bytes == handlers)? as u32;
        let driver = place.checked_sub((COMMANDS - DRIVER).into())?;
        let offset = |(bank, address)| mapping.offset(bank, address).map(|o| o as u32);
        let songs = offset(address_in(rom, &FIND_SONG)?)?;
        let shared = offset(address_in(rom, &FIND_SHARED)?)?;
        let lists = address_in(rom, &FIND_LIST)?;
        let samples = offset(address_in(rom, &FIND_SAMPLE)?)?;
        let song = |i: u32| pointer(rom, mapping, songs + i * 3).filter(|at| is_song(rom, *at));
        let songs: Vec<u32> = (0..MAX_SONGS).map_while(song).collect();
        let list_bank = lists.0;
        let lists = offset(lists)?;
        (!songs.is_empty()).then_some(Self { mapping, driver, songs, shared, lists, list_bank, samples })
    }

    fn numbers(rom: Reader, at: u32) -> Vec<u8> {
        let number = |i: u32| rom.u16(at + i * 2).and_then(|n| u8::try_from(n).ok());
        (0..MAX_SAMPLES as u32).map_while(number).collect()
    }

    /// The samples in memory for a song, in order.
    fn samples_for(&self, rom: Reader, song: u32) -> Vec<u8> {
        let mut numbers = Self::numbers(rom, self.shared);
        let list = rom.u16(self.lists + song * 2).and_then(|at| self.mapping.offset(self.list_bank, at));
        numbers.extend(list.map(|at| Self::numbers(rom, at as u32)).unwrap_or_default());
        numbers
    }

    /// Every sample that is loaded for any song.
    fn loaded(&self, rom: Reader) -> BTreeSet<u8> {
        (0..self.songs.len() as u32).flat_map(|song| self.samples_for(rom, song)).collect()
    }

    fn sample(&self, rom: Reader, number: u8) -> Option<SampleData> {
        let at = pointer(rom, self.mapping, self.samples + u32::from(number) * 3)?;
        Some(SampleData { turn: rom.u16(at)?, length: rom.u16(at + 2)?, data: at + 4 })
    }

    /// The chip's memory with a song loaded, but without samples.
    fn memory(&self, rom: Reader, song: u32) -> Memory {
        let mut memory = Memory::new();
        memory.place(rom, DRIVER, self.driver, DRIVER_LENGTH);
        let at = self.songs[song as usize];
        memory.place(rom, SONG, at + 4, rom.u16(at).unwrap_or(0));
        memory
    }
}

/// The position in the ROM that three bytes there point to.
fn pointer(rom: Reader, mapping: Mapping, at: u32) -> Option<u32> {
    let [low, high, bank] = rom.array(at)?;
    mapping.offset(bank, u16::from_le_bytes([low, high])).map(|o| o as u32)
}

fn is_song(rom: Reader, at: u32) -> bool {
    let (Some(length), Some(SONG)) = (rom.u16(at), rom.u16(at + 2)) else { return false };
    let inside = |i: u32| rom.u16(at + 4 + i * 2).is_some_and(|p| (SONG..SONG + length).contains(&p));
    (SONG_HEADER..0x8000).contains(&length)
        && rom.bytes(at + 4, length.into()).is_some()
        && (0..VOICES as u32).all(inside)
}

impl SoundDriver for Rare {
    fn id(&self) -> &'static str {
        "rare"
    }

    fn name(&self) -> &'static str {
        "Rare SNES (Donkey Kong Country)"
    }

    fn system(&self) -> System {
        System::Snes
    }

    fn detect(&self, rom: &RomImage) -> Vec<Candidate> {
        let game = Mapping::of(&rom.data).and_then(|mapping| Game::find(Reader(&rom.data), mapping));
        let candidate = |g: Game| Candidate { offset: g.driver, songs: g.songs.len(), confidence: 1.0 };
        game.map(candidate).into_iter().collect()
    }

    fn candidate_at(&self, rom: &RomImage, offset: u32) -> Result<Candidate> {
        let found = self.detect(rom).into_iter().find(|c| c.offset == offset);
        found.with_context(|| format!("Rare's driver isn't at offset {offset:#x}"))
    }

    fn extract(
        &self,
        image: &RomImage,
        candidate: &Candidate,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Project> {
        let rom = Reader(&image.data);
        let mapping = Mapping::of(&image.data).context("the ROM's header is damaged")?;
        let game = Game::find(rom, mapping).context("the driver is damaged")?;
        let total = game.songs.len();

        let mut filters = Vec::new();
        let mut read = Vec::new();
        for index in 0..total as u32 {
            progress(Progress { done: read.len(), total });
            read.push((index, sequence::parse(&game.memory(rom, index), &mut filters)));
        }
        let mut usage = Usage::default();
        let notes = read.iter().flat_map(|(_, song)| &song.voices).flat_map(|v| &v.notes);
        notes.for_each(|note| usage.add(note));
        let used = usage.programs();
        let loaded = bank::load(rom, &game, &used);
        let bank = BankId(0);
        let programs = &loaded.banks[&bank].programs;

        let mut warnings = loaded.warnings;
        let mut songs = BTreeMap::new();
        for (index, song) in read {
            let name = format!("Song {index:03}");
            warnings.extend(song.warnings.iter().map(|w| format!("{name} {w}")));
            let tempo = tempo(&song.voices);
            let tracks: Vec<ParsedTrack> = song.voices.into_iter().map(|v| track(v, &used)).collect();
            let mut song = Song {
                name,
                category: Category::Music,
                favourite: false,
                ticks_per_quarter: sequence::TICKS_PER_QUARTER,
                tempo,
                tracks: parsed::tracks(tracks, Some(programs)),
                bank: Some(bank),
                reverb: None,
                volume: 127,
                priority: 0,
                origin: Some(SongOrigin { index, address: game.songs[index as usize], player: 0 }),
            };
            song.category = parsed::guess_category(&song);
            if song.note_count() > 0 {
                songs.insert(SongId(index), song);
            }
        }
        progress(Progress { done: total, total });
        Ok(Project {
            name: if image.title.is_empty() { "Untitled".into() } else { image.title.clone() },
            source: Some(image.source_info(candidate.offset)),
            driver: profile(self, filters),
            songs,
            instruments: loaded.instruments,
            banks: loaded.banks,
            samples: loaded.samples,
            warnings,
        })
    }
}

/// The song sets both sides' volumes. Gives the louder one, how far it is to that
/// side, and which sides are upside down.
fn balance(volume: [i8; 2]) -> [i32; 3] {
    let [left, right] = volume.map(|v| i32::from(v.unsigned_abs().min(127)));
    let (louder, quieter) = (left.max(right), left.min(right));
    // Every pair of volumes comes back exactly from these.
    let pan = if louder == 0 { 0 } else { MAX_PAN - (quieter * MAX_PAN * 2 + louder) / (louder * 2) };
    let turned = i32::from(volume[0] < 0) | i32::from(volume[1] < 0) << 1;
    [louder, if left > right { -pan } else { pan }, turned]
}

/// The settings a note begins with, or `None` for those that make no difference.
fn settings(note: &Note, program: &Program) -> [(Param, Option<i32>); 20] {
    let settings = &note.settings;
    let [volume, pan, turned] = balance(settings.volume);
    let (vibrato, tremolo, slide) = (settings.vibrato, settings.tremolo, settings.slide);
    let adsr = bank::envelope(settings.adsr);
    let own = adsr == program.envelope;
    let envelope = |value: u8| Some(if own { -1 } else { value.into() });
    [
        (Param::Volume, Some(volume)),
        (Param::Pan, Some(pan)),
        (Param::Surround, Some(turned)),
        (Param::Attack, envelope(adsr[0] & 15)),
        (Param::Decay, envelope(adsr[0] >> 4 & 7)),
        (Param::Sustain, envelope(adsr[1] >> 5)),
        (Param::Release, envelope(adsr[1] & 31)),
        (Param::ModDepth, Some(vibrato.map_or(0, |v| v.step.min(127).into()))),
        (Param::LfoSpeed, vibrato.map(|v| v.length.into())),
        (Param::LfoPause, vibrato.map(|v| v.pause.into())),
        (Param::LfoDelay, vibrato.map(|v| v.delay.into())),
        (Param::TremoloDepth, Some(tremolo.map_or(0, |t| t.step.min(127).into()))),
        (Param::TremoloSpeed, tremolo.map(|t| t.length.into())),
        (Param::TremoloPause, tremolo.map(|t| t.pause.into())),
        (Param::TremoloDelay, tremolo.map(|t| t.delay.into())),
        (Param::SlideStep, Some(slide.map_or(0, |s| s.step.into()))),
        (Param::SlideLength, slide.map(|s| s.steps.into())),
        (Param::SlidePause, slide.map(|s| s.pause.into())),
        (Param::SlideDelay, slide.map(|s| s.delay.into())),
        (Param::SlideBack, slide.map(|s| s.back.into())),
    ]
}

/// Changes of tempo count for all voices, so those of voices that loop go on until all
/// of them do.
fn tempo(voices: &[Voice]) -> Vec<TempoPoint> {
    let end = voices.iter().map(|v| v.end).max().unwrap_or(0);
    let mut all = ParsedTrack::default();
    for voice in voices {
        all.tempo.extend(&voice.tempo);
        let Some(range) = voice.loop_range else { continue };
        let repeated = voice.tempo.iter().filter(|t| t.tick >= range.start);
        let passes = |t: &TempoPoint| (t.tick..end).step_by((range.end - range.start) as usize).skip(1);
        all.tempo.extend(repeated.flat_map(|t| passes(t).map(|tick| TempoPoint { tick, ..*t })));
    }
    parsed::tempo(&[all], 120.0)
}

fn value_at(lane: &[Point], tick: u32) -> Option<i32> {
    lane[..lane.partition_point(|p| p.tick <= tick)].last().map(|p| p.value)
}

fn put(lane: &mut Vec<Point>, tick: u32, value: i32) {
    let at = lane.partition_point(|p| p.tick < tick);
    match lane.get_mut(at).filter(|p| p.tick == tick) {
        Some(point) => point.value = value,
        None => lane.insert(at, Point { tick, value }),
    }
}

fn track(voice: Voice, used: &BTreeMap<(u8, i8), Program>) -> ParsedTrack {
    let mut lanes: BTreeMap<Param, Vec<Point>> = BTreeMap::new();
    let mut programs: Vec<Point> = Vec::new();
    for (param, point) in voice.points {
        put(lanes.entry(param).or_default(), point.tick, point.value);
    }
    let default = |param| params().iter().find(|s| s.param == param).map_or(0, |s| s.default);
    let mut notes = Vec::new();
    for note in &voice.notes {
        let Some(program) = used.get(&(note.settings.sample, note.settings.tune)) else { continue };
        for (param, value) in settings(note, program) {
            let lane = lanes.get(&param).map_or(&[][..], Vec::as_slice);
            let before = lane.last().map_or_else(|| default(param), |p| p.value);
            if let Some(value) = value.filter(|value| *value != before) {
                put(lanes.entry(param).or_default(), note.start, value);
            }
        }
        let number = i32::from(program.number);
        if programs.last().is_none_or(|p| p.value != number) {
            programs.push(Point { tick: note.start, value: number });
        }
        notes.push(ParsedNote {
            start: note.start,
            length: note.length,
            key: program.key(note.pitch),
            velocity: 127,
            program: None,
        });
    }
    // The loop's first note takes its settings again, if they changed since.
    let first = voice.loop_range.and_then(|range| notes.iter().find(|n| n.start >= range.start));
    if let Some(start) = first.map(|n| n.start) {
        let own = lanes.iter_mut().filter(|(param, _)| !IMMEDIATE.contains(param));
        for (default, lane) in own.map(|(p, lane)| (default(*p), lane)).chain([(0, &mut programs)]) {
            let value = value_at(lane, start).unwrap_or(default);
            if lane.last().is_some_and(|last| last.value != value) {
                put(lane, start, value);
            }
        }
    }
    ParsedTrack {
        notes,
        programs: programs.iter().map(|p| (p.tick, p.value as u16)).collect(),
        automation: lanes,
        raw: voice.raw,
        loop_range: voice.loop_range,
        end: voice.end,
        ..ParsedTrack::default()
    }
}

/// Settings that don't wait for the next note.
const IMMEDIATE: [Param; 6] = [
    Param::MasterVolume,
    Param::EchoSend,
    Param::EchoLeft,
    Param::EchoRight,
    Param::EchoFeedback,
    Param::EchoFilter,
];

fn params() -> &'static [ParamSpec] {
    const fn spec(param: Param, min: i32, max: i32, default: i32) -> ParamSpec {
        ParamSpec { param, min, max, default }
    }
    const PARAMS: &[ParamSpec] = &[
        spec(Param::Volume, 0, 127, 0),
        spec(Param::Pan, -MAX_PAN - 1, MAX_PAN, 0),
        spec(Param::Surround, 0, 3, 0),
        spec(Param::PitchBend, -8192, 8191, 0),
        spec(Param::BendRange, 0, 127, 2),
        spec(Param::Tune, -128, 127, 0),
        spec(Param::ModDepth, 0, 127, 0),
        spec(Param::LfoSpeed, 0, 255, 4),
        spec(Param::LfoPause, 0, 255, 2),
        spec(Param::LfoDelay, 0, 255, 0),
        spec(Param::TremoloDepth, 0, 127, 0),
        spec(Param::TremoloSpeed, 0, 255, 4),
        spec(Param::TremoloPause, 0, 255, 2),
        spec(Param::TremoloDelay, 0, 255, 0),
        spec(Param::SlideStep, -128, 127, 0),
        spec(Param::SlideLength, 0, 255, 8),
        spec(Param::SlidePause, 0, 255, 1),
        spec(Param::SlideDelay, 0, 255, 0),
        spec(Param::SlideBack, 0, 255, 0),
        spec(Param::Attack, -1, 15, -1),
        spec(Param::Decay, -1, 7, -1),
        spec(Param::Sustain, -1, 7, -1),
        spec(Param::Release, -1, 31, -1),
        spec(Param::EchoSend, 0, 1, 0),
        spec(Param::EchoLeft, -128, 127, 0),
        spec(Param::EchoRight, -128, 127, 0),
        spec(Param::EchoFeedback, -128, 127, 0),
        spec(Param::EchoDelay, 0, 15, ECHO_DELAY),
        spec(Param::EchoFilter, 0, 255, 0),
        spec(Param::MasterVolume, 0, 127, MAIN_VOLUME),
    ];
    PARAMS
}

fn profile(driver: &Rare, mut filters: Vec<[i8; 8]>) -> DriverProfile {
    if filters.is_empty() {
        filters.push([127, 0, 0, 0, 0, 0, 0, 0]);
    }
    let mut params = params().to_vec();
    let last = filters.len() as i32 - 1;
    params.iter_mut().filter(|s| s.param == Param::EchoFilter).for_each(|s| s.max = last);
    DriverProfile {
        id: driver.id().into(),
        name: driver.name().into(),
        ticks_per_quarter: sequence::TICKS_PER_QUARTER,
        max_tracks: VOICES as u16,
        max_sample_voices: VOICES as u16,
        max_pulse_voices: 0,
        max_noise_voices: 0,
        mix_rate: OUTPUT_RATE,
        frame_rate: sequence::FRAME_RATE,
        master_volume: 1.0,
        default_reverb: 0,
        params,
        snes: Some(SnesTables {
            early: false,
            main_volume: MAIN_VOLUME as u8,
            velocities: Vec::new(),
            pan: Vec::new(),
            echo_filters: filters,
        }),
    }
}

/// The chip's memory with a song loaded, for running the game's own driver to compare
/// with ours. Samples are left out, as the driver never looks at them.
#[doc(hidden)]
pub fn chip_memory(image: &RomImage, song: SongId) -> Option<(Vec<u8>, u16)> {
    let rom = Reader(&image.data);
    let game = Game::find(rom, Mapping::of(&image.data)?)?;
    game.songs.get(song.0 as usize)?;
    Some((game.memory(rom, song.0).data, ENTRY))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volumes_survive_as_volume_and_pan() {
        for left in -127..=127i8 {
            for right in -127..=127i8 {
                let [volume, pan, turned] = balance([left, right]);
                let quieter = (volume * (MAX_PAN - pan.abs()) * 2 + MAX_PAN) / (MAX_PAN * 2);
                let sides = if pan < 0 { [volume, quieter] } else { [quieter, volume] };
                let sign = |side: usize| if turned >> side & 1 != 0 { -1 } else { 1 };
                assert_eq!([sides[0] * sign(0), sides[1] * sign(1)], [left, right].map(i32::from));
            }
        }
    }
}
