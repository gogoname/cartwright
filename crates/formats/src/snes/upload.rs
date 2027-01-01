//! Finds what games send to the sound chip, and rebuilds its memory from that.
//!
//! The chip has 64 KB of its own. Games fill it in blocks, each with a length and a
//! destination, and end with an empty block that says where the program starts.

use std::collections::BTreeMap;

use super::Mapping;
use crate::rom::Reader;

pub(super) const MEMORY: usize = 0x10000;
/// Below this are the chip's registers and the program's variables.
const LOWEST: u16 = 0x200;
const MAX_BLOCKS: usize = 256;
/// Marks memory that no upload has filled.
const NOWHERE: u32 = u32::MAX;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Upload {
    pub offset: u32,
    pub entry: u16,
    /// Destination, length and position in the ROM.
    blocks: Vec<(u16, u16, u32)>,
}

impl Upload {
    pub fn read(rom: Reader, offset: u32) -> Option<Self> {
        let mut blocks = Vec::new();
        let mut at = offset;
        loop {
            let (length, address) = (rom.u16(at)?, rom.u16(at + 2)?);
            at += 4;
            if length == 0 {
                let entry = address;
                return (!blocks.is_empty()).then_some(Self { offset, entry, blocks });
            }
            let fits = usize::from(address) + usize::from(length) <= MEMORY;
            if address < LOWEST || !fits || blocks.len() >= MAX_BLOCKS {
                return None;
            }
            rom.bytes(at, length.into())?;
            blocks.push((address, length, at));
            at += u32::from(length);
        }
    }

    /// Whether the other's blocks are all in this one, which then began too early.
    pub fn contains(&self, other: &Self) -> bool {
        self.blocks.ends_with(&other.blocks)
    }

    /// Where the largest block goes.
    pub fn largest(&self) -> u16 {
        self.blocks.iter().max_by_key(|(_, length, _)| *length).map_or(0, |(address, ..)| *address)
    }

    pub fn size(&self) -> usize {
        self.blocks.len()
    }

    pub fn covers(&self, address: u16) -> bool {
        self.blocks.iter().any(|(start, length, _)| {
            (usize::from(*start)..usize::from(*start) + usize::from(*length)).contains(&address.into())
        })
    }
}

/// Every upload the game's code refers to, by position in the ROM.
pub(super) fn find(rom: Reader, mapping: Mapping) -> BTreeMap<u32, Upload> {
    let mut found = BTreeMap::new();
    let data = rom.0;
    let target = |low: u8, high: u8, bank: u8| {
        let offset = mapping.offset(bank, u16::from_le_bytes([low, high]))? as u32;
        Upload::read(rom, offset)
    };
    let mut keep = |upload: Upload| {
        found.entry(upload.offset).or_insert(upload);
    };
    for at in 0..data.len() {
        // Loads each byte of the address: LDA #low, STA, LDA #high, STA, LDA #bank.
        if data[at] == 0xA9 && at + 12 < data.len() {
            let store = |at: usize| match data[at] {
                0x85 => Some(at + 2),
                0x8D => Some(at + 3),
                _ => None,
            };
            let load = |at: usize| (data.get(at) == Some(&0xA9)).then(|| data.get(at + 1).copied())?;
            let address = || {
                let low = load(at)?;
                let next = store(at + 2)?;
                let high = load(next)?;
                let bank = load(store(next + 2)?)?;
                target(low, high, bank)
            };
            address().map(&mut keep);
        }
        // A long call with the address straight after it.
        if data[at] == 0x22 && at + 7 <= data.len() {
            target(data[at + 4], data[at + 5], data[at + 6]).map(&mut keep);
        }
        // A list of addresses. Two in a row that work are no accident.
        if let Some(&[a, b, c, d, e, f]) = data.get(at..at + 6)
            && let (Some(first), Some(second)) = (target(a, b, c), target(d, e, f))
            && first.entry == second.entry
        {
            keep(first);
            keep(second);
        }
    }
    found
}

/// The sound chip's memory, and where in the ROM each byte came from.
#[derive(Clone)]
pub(super) struct Memory {
    pub data: Vec<u8>,
    origin: Vec<u32>,
}

impl Memory {
    pub fn new() -> Self {
        Self { data: vec![0; MEMORY], origin: vec![NOWHERE; MEMORY] }
    }

    pub fn load(&mut self, rom: Reader, upload: &Upload) {
        for (address, length, offset) in &upload.blocks {
            self.place(rom, *address, *offset, *length);
        }
    }

    /// Copies part of the ROM here, or nothing if either end of it doesn't fit.
    pub fn place(&mut self, rom: Reader, address: u16, offset: u32, length: u16) {
        let range = usize::from(address)..usize::from(address) + usize::from(length);
        let Some(bytes) = rom.bytes(offset, range.len()).filter(|_| range.end <= MEMORY) else { return };
        self.data[range.clone()].copy_from_slice(bytes);
        for (origin, from) in self.origin[range].iter_mut().zip(offset..) {
            *origin = from;
        }
    }

    pub fn u8(&self, at: u16) -> u8 {
        self.data[usize::from(at)]
    }

    pub fn u16(&self, at: u16) -> u16 {
        u16::from_le_bytes([self.u8(at), self.u8(at.wrapping_add(1))])
    }

    /// Where in the ROM this came from, or `None` if nothing was loaded here.
    pub fn origin(&self, at: u16) -> Option<u32> {
        Some(self.origin[usize::from(at)]).filter(|o| *o != NOWHERE)
    }

    pub fn array<const N: usize>(&self, at: u16) -> Option<[u8; N]> {
        let at = usize::from(at);
        self.origin.get(at..at + N)?.iter().all(|o| *o != NOWHERE).then_some(())?;
        self.data[at..at + N].try_into().ok()
    }
}
