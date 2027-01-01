//! Nintendo's own SNES sound driver, known as N-SPC, which many of its games share.
//!
//! The driver runs on the sound chip, so this first works out what the chip's memory
//! holds. Games swap parts of it as they go, for example between levels. Each such
//! set has its own songs and often its own instruments.

mod bank;
mod driver;
mod packs;
mod sequence;

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};
use cartwright_core::{
    Category, DriverProfile, Param, ParamSpec, Project, SnesTables, Song, SongId, SongOrigin,
};

use super::Mapping;
use super::upload::{self, Memory, Upload};
use crate::parsed::{self, ParsedTrack};
use crate::rom::Reader;
use crate::{Candidate, Progress, RomImage, SoundDriver, System};
use bank::BankLoader;
use driver::Driver;
use packs::Packs;

/// Songs are numbered from here in the second set, and so on.
const SET_IDS: u32 = 100;
const MAX_SONGS: u16 = SET_IDS as u16;
/// The driver counts this many times a second.
const FRAME_RATE: f64 = 500.0;
const OUTPUT_RATE: u32 = 32_000;
/// Games count either 24 or 48 ticks for a quarter note, without saying which. At
/// 24, a typical tempo above this would be faster than any normal music.
const FASTEST_USUAL_TEMPO: u8 = 44;
const PAN_POSITIONS: usize = 21;
/// Fades can go this far past either side.
const PAN_OVERSHOOT: i32 = 7;

pub struct Nspc;

/// What the chip's memory holds at some point in the game.
struct Set {
    memory: Memory,
    driver: Driver,
    /// Sets with the same instruments share a bank.
    bank: u32,
    /// Added to each number, to tell songs in different sets apart.
    first_id: u32,
    /// Number and address of each song that isn't in an earlier set.
    songs: Vec<(u16, u16)>,
}

struct Found {
    /// Where the driver's upload is.
    offset: u32,
    entry: u16,
    sets: Vec<Set>,
}

/// Finds the driver, and every state of memory with songs in it.
fn sets(rom: Reader, mapping: Mapping) -> Option<Found> {
    uploaded_sets(rom, mapping).or_else(|| packed_sets(rom, mapping))
}

/// For games that load a few packs for each song.
fn packed_sets(rom: Reader, mapping: Mapping) -> Option<Found> {
    let packs = Packs::find(rom, mapping)?;
    let mut seen = BTreeSet::new();
    let mut banks = Vec::new();
    let mut sets = Vec::new();
    for (number, song) in (1..).zip(&packs.songs) {
        let memory = packs.memory(rom, *song);
        let at = memory.u16(packs.driver.songs.wrapping_add(number * 2));
        if !is_song(&memory, at) || !seen.insert(memory.origin(at)) {
            continue;
        }
        let instruments = &song[..2];
        let bank = banks.iter().position(|b| *b == instruments).unwrap_or_else(|| {
            banks.push(instruments);
            banks.len() - 1
        });
        let driver = packs.driver.clone();
        sets.push(Set { memory, driver, bank: bank as u32, first_id: 0, songs: vec![(number, at)] });
    }
    Some(Found { offset: packs.offset, entry: packs.entry, sets })
}

/// For games that upload a list of songs at a time.
fn uploaded_sets(rom: Reader, mapping: Mapping) -> Option<Found> {
    let uploads = upload::find(rom, mapping);
    let with_driver = uploads.values().filter(|u| u.covers(u.entry)).filter_map(|upload| {
        let mut memory = Memory::new();
        memory.load(rom, upload);
        Driver::find(&memory).map(|driver| (upload, memory, driver))
    });
    // Other data that happens to run into the upload can look like one too.
    let (engine, base, driver) = with_driver.min_by_key(|(upload, ..)| upload.size())?;
    // The rest of the driver's data: uploads with no songs are always there.
    let table = driver.songs.wrapping_add(2);
    let related = |u: &&Upload| u.entry == engine.entry && !u.contains(engine);
    let has_songs = |u: &Upload| u.covers(table) || (1..MAX_SONGS).any(|n| u.covers(driver.songs + n * 2));
    let mut common = base;
    for upload in uploads.values().filter(related).filter(|u| !has_songs(u)) {
        common.load(rom, upload);
    }
    let mut seen = BTreeSet::new();
    let mut sets = Vec::new();
    let others = uploads.values().filter(related).filter(|u| has_songs(u));
    for upload in std::iter::once(None).chain(others.map(Some)) {
        let mut memory = common.clone();
        if let Some(upload) = upload {
            memory.load(rom, upload);
        }
        let songs: Vec<(u16, u16)> = song_list(&memory, &driver)
            .into_iter()
            .filter(|(_, at)| seen.insert(memory.origin(*at)))
            .collect();
        if !songs.is_empty() {
            let bank = sets.len() as u32;
            sets.push(Set { memory, driver: driver.clone(), bank, first_id: bank * SET_IDS, songs });
        }
    }
    Some(Found { offset: engine.offset, entry: engine.entry, sets })
}

/// The songs in memory. The list has no end mark, but the songs often follow it.
fn song_list(memory: &Memory, driver: &Driver) -> Vec<(u16, u16)> {
    let mut found = Vec::new();
    let mut end = u16::MAX;
    for number in 1..MAX_SONGS {
        let entry = driver.songs.wrapping_add(number * 2);
        if entry >= end || memory.origin(entry).is_none() {
            break;
        }
        let song = memory.u16(entry);
        if song > entry {
            end = end.min(song);
        }
        if is_song(memory, song) {
            found.push((number, song));
        }
    }
    found
}

/// Whether a list of patterns starts here, the first of which has something to play.
fn is_song(memory: &Memory, at: u16) -> bool {
    let loaded = |at: u16| at >= 0x200 && memory.origin(at).is_some();
    if !loaded(at) {
        return false;
    }
    let pattern = memory.u16(at);
    let voices = (0..sequence::VOICES as u16).map(|i| memory.u16(pattern.wrapping_add(i * 2)));
    loaded(pattern)
        && voices.clone().all(|v| v < 0x100 || loaded(v))
        && voices.clone().any(loaded)
        // The list goes on with patterns, repeats or its end.
        && matches!(memory.u16(at.wrapping_add(2)), next if next < 0x100 || loaded(next))
}

impl SoundDriver for Nspc {
    fn id(&self) -> &'static str {
        "nspc"
    }

    fn name(&self) -> &'static str {
        "Nintendo SNES standard (N-SPC)"
    }

    fn system(&self) -> System {
        System::Snes
    }

    fn detect(&self, rom: &RomImage) -> Vec<Candidate> {
        let Some(mapping) = Mapping::of(&rom.data) else { return Vec::new() };
        let Some(Found { offset, sets, .. }) = sets(Reader(&rom.data), mapping) else { return Vec::new() };
        let songs = sets.iter().map(|s| s.songs.len()).sum();
        if songs == 0 { Vec::new() } else { vec![Candidate { offset, songs, confidence: 1.0 }] }
    }

    fn candidate_at(&self, rom: &RomImage, offset: u32) -> Result<Candidate> {
        let found = self.detect(rom).into_iter().find(|c| c.offset == offset);
        found.with_context(|| format!("there is no N-SPC driver at offset {offset:#x}"))
    }

    fn extract(
        &self,
        image: &RomImage,
        candidate: &Candidate,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Project> {
        let mapping = Mapping::of(&image.data).context("the ROM's header is damaged")?;
        let Found { sets, .. } = sets(Reader(&image.data), mapping).context("the driver is damaged")?;
        ensure!(!sets.is_empty(), "the driver has no songs");
        let total = candidate.songs;

        let mut read = Vec::new();
        for (index, set) in sets.iter().enumerate() {
            for (number, at) in &set.songs {
                progress(Progress { done: read.len(), total });
                let song = sequence::parse(&set.memory, &set.driver, *at);
                read.push((index, *number, set.memory.origin(*at).unwrap_or(0), song));
            }
        }
        let ticks_per_quarter = ticks_per_quarter(&read);
        // Some songs ask for filters past the end of the list, and get whatever is there.
        let asked = read.iter().flat_map(|(.., song)| &song.tracks);
        let asked = asked.flat_map(|t| t.automation.get(&Param::EchoFilter)).flatten().map(|p| p.value);
        let filters = asked.max().unwrap_or(0) + 1;

        let mut loader = BankLoader::default();
        let mut banks = BTreeMap::new();
        for set in &sets {
            if banks.contains_key(&set.bank) {
                continue;
            }
            let mine = read.iter().filter(|(i, ..)| sets[*i].bank == set.bank);
            let tracks = mine.flat_map(|(.., song)| &song.tracks);
            let used = tracks.flat_map(|t| &t.programs).map(|p| p.1);
            banks.insert(set.bank, loader.load(set.bank, &set.memory, &set.driver, &used.collect()));
        }

        let mut warnings = Vec::new();
        let mut missing = BTreeSet::new();
        let mut songs = BTreeMap::new();
        for (index, number, address, song) in read {
            let id = SongId(sets[index].first_id + u32::from(number));
            let name = format!("Song {:03}", id.0);
            warnings.extend(song.warnings.iter().map(|w| format!("{name} {w}")));
            let bank = banks[&sets[index].bank];
            let programs = &loader.banks[&bank].programs;
            for (_, program) in song.tracks.iter().flat_map(|t| &t.programs) {
                if !programs.contains_key(program) {
                    missing.insert((sets[index].bank, *program));
                }
            }
            let tempo = sequence::tempo_points(&song.tempo, ticks_per_quarter);
            let song = Song {
                name,
                category: Category::Music,
                favourite: false,
                ticks_per_quarter,
                tempo,
                tracks: parsed::tracks(used(song.tracks), Some(programs)),
                bank: Some(bank),
                reverb: None,
                volume: 127,
                priority: 0,
                origin: Some(SongOrigin { index: id.0, address, player: 0 }),
            };
            // Some entries are only there to stop the music, and some songs are kept
            // again in several sets.
            let copy = |other: &Song| other.tempo == song.tempo && other.tracks == song.tracks;
            if song.note_count() > 0 && !songs.values().any(copy) {
                songs.insert(id, song);
            }
        }
        for (set, program) in missing {
            warnings.push(format!("Instrument {program} of set {set} is played but doesn't exist"));
        }
        progress(Progress { done: total, total });
        let first = &sets[0];
        Ok(Project {
            name: if image.title.is_empty() { "Untitled".into() } else { image.title.clone() },
            source: Some(image.source_info(candidate.offset)),
            driver: profile(self, &first.memory, &first.driver, ticks_per_quarter, filters),
            songs,
            instruments: loader.instruments,
            banks: loader.banks,
            samples: loader.samples,
            warnings,
        })
    }
}

type Read = (usize, u16, u32, sequence::Song);

fn ticks_per_quarter(songs: &[Read]) -> u16 {
    let mut tempos: Vec<u8> = songs.iter().filter_map(|(.., song)| Some(song.tempo.last()?.1)).collect();
    tempos.sort_unstable();
    let typical = tempos.get(tempos.len() / 2).copied().unwrap_or(0);
    if typical > FASTEST_USUAL_TEMPO { 48 } else { 24 }
}

/// Leaves out voices the song never uses, but not ones that hold its settings.
fn used(mut tracks: Vec<ParsedTrack>) -> Vec<ParsedTrack> {
    let idle = |t: &ParsedTrack| {
        t.notes.is_empty() && t.raw.is_empty() && t.automation.keys().all(|p| *p == Param::EchoSend)
    };
    // Only at the end, so that the numbers stay the console's.
    while tracks.last().is_some_and(idle) {
        tracks.pop();
    }
    tracks
}

fn profile(
    driver: &Nspc,
    memory: &Memory,
    found: &Driver,
    ticks_per_quarter: u16,
    filters: i32,
) -> DriverProfile {
    let bytes =
        |at: u16, count: usize| (0..count as u16).map(|i| memory.u8(at.wrapping_add(i))).collect::<Vec<u8>>();
    let mut pan = bytes(found.pan, PAN_POSITIONS + 1);
    let overshoot = if found.loose_fades { PAN_OVERSHOOT } else { 0 };
    if overshoot > 0 {
        pan.extend(bytes(found.pan.wrapping_add(0xFF), 2));
    }
    let filters = filters.max(if found.early { 2 } else { 4 });
    let filter =
        |i: u16| std::array::from_fn(|k| memory.u8(found.filters.wrapping_add(i * 8 + k as u16)) as i8);
    let spec = |param, min, max, default| ParamSpec { param, min, max, default };
    DriverProfile {
        id: driver.id().into(),
        name: driver.name().into(),
        ticks_per_quarter,
        max_tracks: sequence::VOICES as u16,
        max_sample_voices: sequence::VOICES as u16,
        max_pulse_voices: 0,
        max_noise_voices: sequence::VOICES as u16,
        mix_rate: OUTPUT_RATE,
        frame_rate: FRAME_RATE,
        master_volume: 1.0,
        default_reverb: 0,
        params: vec![
            spec(Param::Volume, 0, 255, 255),
            spec(Param::Pan, -64 - overshoot, 63 + overshoot, 0),
            spec(Param::PitchBend, -sequence::MAX_BEND - 1, sequence::MAX_BEND, 0),
            spec(Param::BendRange, 0, 127, sequence::BEND_RANGE),
            spec(Param::Tune, 0, 255, 0),
            spec(Param::ModDepth, 0, 255, 0),
            spec(Param::LfoSpeed, 0, 255, 0),
            spec(Param::LfoDelay, 0, 255, 0),
            spec(Param::LfoFade, 0, 255, 0),
            spec(Param::Stall, 0, 1, 0),
            spec(Param::TremoloDepth, 0, 255, 0),
            spec(Param::TremoloSpeed, 0, 255, 0),
            spec(Param::TremoloDelay, 0, 255, 0),
            spec(Param::Surround, 0, 3, 0),
            spec(Param::EchoSend, 0, 1, 0),
            spec(Param::EchoLeft, -128, 127, 0),
            spec(Param::EchoRight, -128, 127, 0),
            spec(Param::EchoDelay, 0, 15, 0),
            spec(Param::EchoFeedback, -128, 127, 0),
            spec(Param::EchoFilter, 0, filters - 1, 0),
            spec(Param::MasterVolume, 0, 255, 0xC0),
        ],
        snes: Some(SnesTables {
            early: found.early,
            main_volume: found.main_volume,
            velocities: bytes(found.velocities, 16),
            pan,
            echo_filters: (0..filters as u16).map(filter).collect(),
        }),
    }
}

/// The chip's memory while the game has one song's set loaded.
#[doc(hidden)]
pub struct Chip {
    pub memory: Vec<u8>,
    /// Where the driver starts.
    pub entry: u16,
    /// Number to ask the driver for.
    pub song: u8,
    pub early: bool,
}

/// For running a game's own driver, to compare with ours.
#[doc(hidden)]
pub fn chip_memory(image: &RomImage, song: SongId) -> Option<Chip> {
    let found = sets(Reader(&image.data), Mapping::of(&image.data)?)?;
    let mine = |set: &&Set| set.songs.iter().any(|(number, _)| set.first_id + u32::from(*number) == song.0);
    let set = found.sets.iter().find(mine)?;
    let early = set.driver.early;
    Some(Chip {
        memory: set.memory.data.clone(),
        entry: found.entry,
        song: (song.0 - set.first_id) as u8,
        early,
    })
}
