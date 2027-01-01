//! How some games, like EarthBound, load their music: everything is in packs, which
//! are blocks for the sound chip's memory, and each song names the ones it needs.

use crate::rom::Reader;
use crate::snes::Mapping;
use crate::snes::upload::{Memory, Upload};

use super::driver::Driver;

/// Packs for a song's instruments, twice, and then for its notes.
const PER_SONG: usize = 3;
/// Keeps what's already in memory.
const NO_PACK: u8 = 0xFF;
/// Fewer in a row might be an accident.
const LEAST_PACKS: usize = 8;

pub(super) struct Packs {
    pub driver: Driver,
    /// Position in the ROM, and where the driver starts once loaded.
    pub offset: u32,
    pub entry: u16,
    engine: Memory,
    packs: Vec<Upload>,
    /// From song 1.
    pub songs: Vec<[u8; PER_SONG]>,
}

impl Packs {
    /// Looks for the list of packs, each a bank and then an address. What each song
    /// uses is listed right before, beginning with one that loads the driver.
    pub fn find(rom: Reader, mapping: Mapping) -> Option<Self> {
        let pack = |at: usize| {
            let bytes = rom.0.get(at..at + 3)?;
            let offset = mapping.offset(bytes[0], u16::from_le_bytes([bytes[1], bytes[2]]))?;
            Upload::read(rom, offset as u32).filter(|_| bytes[0] >= 0x80)
        };
        let mut at = 0;
        while at < rom.0.len() {
            // Most places fail on the last one already.
            let whole = pack(at + (LEAST_PACKS - 1) * 3).is_some();
            let packs: Vec<Upload> = (0..usize::from(NO_PACK)).map_while(|i| pack(at + i * 3)).collect();
            if whole
                && packs.len() >= LEAST_PACKS
                && let Some(found) = Self::with_packs(rom, at, packs)
            {
                return Some(found);
            }
            at += 1;
        }
        None
    }

    fn with_packs(rom: Reader, list: usize, packs: Vec<Upload>) -> Option<Self> {
        let (number, engine, driver) = packs.iter().enumerate().find_map(|(i, pack)| {
            let mut memory = Memory::new();
            memory.load(rom, pack);
            Driver::find(&memory).map(|driver| (i as u8, memory, driver))
        })?;
        let known = |pack: &u8| *pack == NO_PACK || usize::from(*pack) < packs.len();
        let mut songs: Vec<[u8; PER_SONG]> = rom.0[..list]
            .rchunks_exact(PER_SONG)
            .map(|song| [song[0], song[1], song[2]])
            .take_while(|song| song.iter().all(known))
            .collect();
        let first = songs.iter().rposition(|song| song.contains(&number))?;
        songs.truncate(first + 1);
        songs.reverse();
        let pack = &packs[usize::from(number)];
        Some(Self { driver, offset: pack.offset, entry: pack.largest(), engine, packs, songs })
    }

    /// The chip's memory when the game plays one of the songs.
    pub fn memory(&self, rom: Reader, song: [u8; PER_SONG]) -> Memory {
        let mut memory = self.engine.clone();
        for pack in song.iter().filter_map(|number| self.packs.get(usize::from(*number))) {
            memory.load(rom, pack);
        }
        memory
    }
}
