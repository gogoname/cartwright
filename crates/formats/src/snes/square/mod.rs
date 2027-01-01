//! Square's SNES sound driver, in the version made for Final Fantasy III (VI in Japan).
//!
//! The game keeps one driver, a list of samples that all songs share, and the songs.
//! Each song names the samples it needs, which are loaded along with it.

mod bank;
mod sequence;

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use cartwright_core::{
    BankId, Category, DriverProfile, Param, ParamSpec, Project, SnesTables, Song, SongId, SongOrigin,
};

use super::Mapping;
use super::upload::Memory;
use crate::parsed::{self, ParsedTrack};
use crate::rom::Reader;
use crate::{Candidate, Progress, RomImage, SoundDriver, System};
use bank::Tuning;
pub(crate) use sequence::ARGUMENTS;
use sequence::{Data, Tables, VOICES};

/// Where the driver runs in the chip's memory, and some of what's in it.
pub(crate) const ENTRY: u16 = 0x0200;
pub(crate) const PITCHES: u16 = 0x178F;
pub(crate) const FILTERS: u16 = 0x17A9;
pub(crate) const LENGTHS: u16 = 0x17D1;
pub(crate) const COMMANDS: u16 = 0x18F9;
const FILTER_COUNT: usize = 4;
/// The driver's lowest key, as a MIDI key.
const LOWEST_KEY: u8 = 10;
/// Songs begin with where their data was and where it ended, and two lists of where
/// each voice starts. The second is for coming in partway, which few songs allow.
const SONG_HEADER: u32 = 0x24;
/// Where the game loads each song, and the tables for its instruments.
const SONG_MEMORY: u16 = 0x1C00;
const INSTRUMENT_SLOTS: u32 = 16;
/// Songs number their own instruments from here.
const FIRST_SLOT: u16 = 0x20;
/// The blocks of data that are always in the chip's memory.
pub(crate) const BLOCKS: [u16; 6] = [0x0200, 0x2C00, 0x4800, 0x1B00, 0x1A80, 0x1A00];
/// Among them are these tables of the samples that are always there, which we number
/// from here.
pub(crate) const FIXED_SAMPLES: u16 = 0x1B00;
pub(crate) const FIXED_ENVELOPES: u16 = 0x1A80;
pub(crate) const FIXED_TUNINGS: u16 = 0x1A00;
const FIXED_COUNT: u16 = 8;
const FIXED: u16 = 0x80;
const MAIN_VOLUME: u8 = 0x3F;
const ECHO_DELAY: i32 = 5;
const OUTPUT_RATE: u32 = 32_000;

pub struct Square;

/// Where everything is in the ROM.
struct Game {
    driver: u32,
    samples: Vec<u32>,
    loops: u32,
    tunings: u32,
    envelopes: u32,
    songs: Vec<u32>,
    /// 16 sample numbers for each song, counted from 1.
    lists: u32,
    /// The chip's memory before any song is loaded.
    memory: Memory,
}

impl Game {
    fn find(rom: Reader, mapping: Mapping) -> Option<Self> {
        let place = rom.0.windows(ARGUMENTS.len()).position(|bytes| bytes == ARGUMENTS)? as u32;
        let driver = place.checked_sub((COMMANDS - ENTRY).into())?;
        // Everything is listed in the same bank as the driver.
        let bank = driver & !0xFFFF;
        let memory = Self::memory(rom, bank)?;
        (bank..bank + 0xFFFF).find_map(|at| Self::lists(rom, mapping, driver, &memory, at))
    }

    /// Loads what's always in the chip's memory. The game lists where each block is,
    /// then where they all go.
    fn memory(rom: Reader, bank: u32) -> Option<Memory> {
        let mut memory = Memory::new();
        let places: Vec<u8> = BLOCKS.iter().flat_map(|b| b.to_le_bytes()).collect();
        let list = rom.bytes(bank, 0xFFFF)?.windows(places.len()).position(|w| w == places)? as u32;
        let list = list.checked_sub(places.len() as u32)?;
        for (i, place) in (0..).zip(BLOCKS) {
            let from = bank + u32::from(rom.u16(bank + list + i * 2)?);
            memory.place(rom, place, from + 2, rom.u16(from)?);
        }
        Some(memory)
    }

    /// Reads the lists if they begin here: how many songs there are, then four lists
    /// about the samples and two about the songs, with nothing in between.
    fn lists(rom: Reader, mapping: Mapping, driver: u32, memory: &Memory, at: u32) -> Option<Self> {
        let pointer = |at: u32| {
            let bytes = rom.bytes(at, 3)?;
            mapping.offset(bytes[2], u16::from_le_bytes([bytes[0], bytes[1]])).map(|o| o as u32)
        };
        let count = u32::from(*rom.bytes(at, 1)?.first()?);
        let sample = |i: u32| {
            let offset = pointer(at + 1 + i * 3)?;
            let length = rom.u16(offset)?;
            (length > 0 && length.is_multiple_of(9)).then_some(offset)
        };
        let samples: Vec<u32> = (0..256).map_while(sample).collect();
        if count == 0 || samples.is_empty() {
            return None;
        }
        // What follows the samples might look like one more.
        (1..=samples.len() as u32).rev().find_map(|found| {
            let loops = at + 1 + found * 3;
            let [tunings, envelopes, songs] = [1, 2, 3].map(|i| loops + found * 2 * i);
            let song = |i: u32| pointer(songs + i * 3).filter(|offset| is_song(rom, *offset));
            Some(Self {
                driver,
                samples: samples[..found as usize].to_vec(),
                loops,
                tunings,
                envelopes,
                songs: (0..count).map(song).collect::<Option<_>>()?,
                lists: songs + count * 3,
                memory: memory.clone(),
            })
        })
    }

    fn pair(&self, rom: Reader, table: u32, fixed: u16, number: u16) -> [u8; 2] {
        let value = match number {
            0 => None,
            FIXED.. => Some(self.memory.u16(fixed + (number - FIXED) * 2)),
            _ => rom.u16(table + u32::from(number - 1) * 2),
        };
        value.unwrap_or(0).to_le_bytes()
    }

    fn tuning(&self, rom: Reader, number: u16) -> Tuning {
        let [coarse, fine] = self.pair(rom, self.tunings, FIXED_TUNINGS, number);
        Tuning { coarse, fine }
    }

    fn envelope(&self, rom: Reader, number: u16) -> [u8; 2] {
        self.pair(rom, self.envelopes, FIXED_ENVELOPES, number)
    }

    /// The samples a song uses, in the order of its own numbers.
    fn instruments(&self, rom: Reader, song: u32) -> Vec<u16> {
        let list = self.lists + song * INSTRUMENT_SLOTS * 2;
        (0..INSTRUMENT_SLOTS).map(|i| rom.u16(list + i * 2).unwrap_or(0)).collect()
    }

    fn driver_bytes(&self, rom: Reader, at: u16, count: usize) -> Vec<u8> {
        rom.bytes(self.driver + u32::from(at - ENTRY), count).unwrap_or_default().to_vec()
    }

    fn parse(&self, rom: Reader, song: u32) -> sequence::Song {
        let at = self.songs[song as usize];
        let word = |i: u32| rom.u16(at + 2 + i).unwrap_or(0);
        let (size, base, end) = (rom.u16(at).unwrap_or(0), word(0), word(2));
        let bytes = rom.bytes(at + 2 + SONG_HEADER, usize::from(size) - SONG_HEADER as usize);
        let starts: [Option<u16>; VOICES] =
            std::array::from_fn(|i| Some(word(4 + i as u32 * 2)).filter(|start| *start != end));
        let fixed = (0..FIXED_COUNT).map(|number| (number, FIXED + number));
        let slots = fixed.chain((FIRST_SLOT..).zip(self.instruments(rom, song)));
        let pitches = self.driver_bytes(rom, PITCHES, 24);
        let tables = Tables {
            lengths: self.driver_bytes(rom, LENGTHS, 14).try_into().unwrap_or([1; 14]),
            pitches: std::array::from_fn(|i| {
                pitches.get(i * 2..i * 2 + 2).map_or(0, |p| u16::from_le_bytes([p[0], p[1]]))
            }),
            tunings: slots.clone().map(|(slot, number)| (slot, self.tuning(rom, number))).collect(),
        };
        let mut song = sequence::parse(Data { bytes: bytes.unwrap_or_default(), base }, starts, &tables);
        let numbers: BTreeMap<u16, u16> = slots.collect();
        for (_, program) in song.tracks.iter_mut().flat_map(|t| &mut t.programs) {
            let number = numbers.get(&(*program & 0xFF)).copied().unwrap_or(0);
            *program = *program & 0xFF00 | number;
        }
        song
    }
}

/// Songs say where they were and how long they are in two ways that must agree. Their
/// addresses may start over from 0 partway.
fn is_song(rom: Reader, at: u32) -> bool {
    let header: Option<Vec<u16>> = (0..3 + VOICES as u32).map(|i| rom.u16(at + i * 2)).collect();
    let Some([size, base, end, starts @ ..]) = header.as_deref() else { return false };
    let length = end.wrapping_sub(*base);
    u32::from(length) + SONG_HEADER == u32::from(*size)
        && rom.bytes(at + 2, usize::from(*size)).is_some()
        && starts.iter().all(|start| start.wrapping_sub(*base) <= length)
}

impl SoundDriver for Square {
    fn id(&self) -> &'static str {
        "square"
    }

    fn name(&self) -> &'static str {
        "Square SNES (Final Fantasy III)"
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
        found.with_context(|| format!("Square's driver isn't at offset {offset:#x}"))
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

        let mut read = Vec::new();
        for index in 0..total as u32 {
            progress(Progress { done: read.len(), total });
            read.push((index, game.parse(rom, index)));
        }
        let programs = read.iter().flat_map(|(_, song)| &song.tracks).flat_map(|t| &t.programs).map(|p| p.1);
        let noises: BTreeSet<u16> = programs.filter(|p| *p >= sequence::NOISE && *p & 0xFF > 0).collect();
        let loaded = bank::load(rom, &game, &noises);
        let bank = BankId(0);
        let programs = &loaded.banks[&bank].programs;

        let mut warnings = Vec::new();
        let mut songs = BTreeMap::new();
        for (index, song) in read {
            let name = format!("Song {index:03}");
            warnings.extend(song.warnings.iter().map(|w| format!("{name} {w}")));
            let mut song = Song {
                name,
                category: Category::Music,
                favourite: false,
                ticks_per_quarter: sequence::TICKS_PER_QUARTER,
                tempo: song.tempo,
                tracks: parsed::tracks(used(song.tracks), Some(programs)),
                bank: Some(bank),
                reverb: None,
                volume: 127,
                priority: 0,
                origin: Some(SongOrigin { index, address: game.songs[index as usize], player: 0 }),
            };
            song.category = parsed::guess_category(&song);
            // Some entries are only there to stop the music.
            if song.note_count() > 0 {
                songs.insert(SongId(index), song);
            }
        }
        progress(Progress { done: total, total });
        Ok(Project {
            name: if image.title.is_empty() { "Untitled".into() } else { image.title.clone() },
            source: Some(image.source_info(candidate.offset)),
            driver: profile(self, &game.driver_bytes(rom, FILTERS, FILTER_COUNT * 8)),
            songs,
            instruments: loaded.instruments,
            banks: loaded.banks,
            samples: loaded.samples,
            warnings,
        })
    }
}

/// Leaves out voices at the end that the song never uses.
fn used(mut tracks: Vec<ParsedTrack>) -> Vec<ParsedTrack> {
    while tracks.last().is_some_and(|t| t.end == 0) {
        tracks.pop();
    }
    tracks
}

fn params() -> &'static [ParamSpec] {
    const fn spec(param: Param, min: i32, max: i32, default: i32) -> ParamSpec {
        ParamSpec { param, min, max, default }
    }
    const PARAMS: &[ParamSpec] = &[
        spec(Param::Volume, 0, 127, 0),
        spec(Param::Pan, -64, 63, 0),
        spec(Param::PitchBend, -sequence::MAX_BEND - 1, sequence::MAX_BEND, 0),
        spec(Param::BendRange, 0, 127, sequence::BEND_RANGE),
        spec(Param::Tune, -128, 127, 0),
        spec(Param::ModDepth, 0, 64, 0),
        spec(Param::ModType, 0, 2, 2),
        spec(Param::LfoSpeed, 0, 255, 18),
        spec(Param::LfoDelay, 0, 255, 0),
        spec(Param::TremoloDepth, 0, 64, 0),
        spec(Param::TremoloType, 0, 2, 1),
        spec(Param::TremoloSpeed, 0, 255, 18),
        spec(Param::TremoloDelay, 0, 255, 0),
        spec(Param::Legato, 0, 1, 0),
        spec(Param::Attack, -1, 15, -1),
        spec(Param::Decay, -1, 7, -1),
        spec(Param::Sustain, -1, 7, -1),
        spec(Param::Release, -1, 31, -1),
        spec(Param::PitchModulation, 0, 1, 0),
        spec(Param::EchoSend, 0, 1, 0),
        spec(Param::EchoLeft, -128, 127, 0),
        spec(Param::EchoRight, -128, 127, 0),
        spec(Param::EchoDelay, 0, 15, ECHO_DELAY),
        spec(Param::EchoFeedback, -128, 127, 0),
        spec(Param::EchoFilter, 0, FILTER_COUNT as i32 - 1, 0),
        spec(Param::MasterVolume, 0, 255, 255),
    ];
    PARAMS
}

fn profile(driver: &Square, filters: &[u8]) -> DriverProfile {
    DriverProfile {
        id: driver.id().into(),
        name: driver.name().into(),
        ticks_per_quarter: sequence::TICKS_PER_QUARTER,
        max_tracks: VOICES as u16,
        max_sample_voices: VOICES as u16,
        max_pulse_voices: 0,
        max_noise_voices: VOICES as u16,
        mix_rate: OUTPUT_RATE,
        frame_rate: sequence::FRAME_RATE,
        master_volume: 1.0,
        default_reverb: 0,
        params: params().to_vec(),
        snes: Some(SnesTables {
            early: false,
            main_volume: MAIN_VOLUME,
            velocities: Vec::new(),
            pan: Vec::new(),
            echo_filters: filters.as_chunks::<8>().0.iter().map(|f| f.map(|b| b as i8)).collect(),
        }),
    }
}

/// The chip's memory with a song loaded, for running the game's own driver to compare
/// with ours. Samples are left out, as the driver never looks at them.
#[doc(hidden)]
pub fn chip_memory(image: &RomImage, song: SongId) -> Option<(Vec<u8>, u16)> {
    let rom = Reader(&image.data);
    let game = Game::find(rom, Mapping::of(&image.data)?)?;
    let mut memory = game.memory.clone();
    let at = *game.songs.get(song.0 as usize)?;
    memory.place(rom, SONG_MEMORY, at + 2, rom.u16(at)?);
    for (slot, number) in game.instruments(rom, song.0).into_iter().enumerate().filter(|(_, n)| *n > 0) {
        let Tuning { coarse, fine } = game.tuning(rom, number);
        memory.data[0x1A40 + slot * 2..][..2].copy_from_slice(&[coarse, fine]);
        memory.data[0x1AC0 + slot * 2..][..2].copy_from_slice(&game.envelope(rom, number));
    }
    Some((memory.data, ENTRY))
}
