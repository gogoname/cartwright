//! The SDAT container: numbered lists of songs, banks and samples, with their files
//! and sometimes the names the developers gave them.

use crate::rom::Reader;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Sequence = 0,
    SequenceArchive = 1,
    Bank = 2,
    WaveArchive = 3,
    Player = 4,
}

/// No list in a real game comes near this.
const MAX_ENTRIES: u32 = 0x1_0000;
const LONGEST_NAME: usize = 200;

#[derive(Clone, Copy)]
pub(super) struct Archive<'a> {
    data: Reader<'a>,
    names: Option<u32>,
    info: u32,
    files: u32,
}

/// How to start one sequence.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Start {
    pub bank: u16,
    pub volume: u8,
    pub priority: u8,
    pub player: u8,
}

impl<'a> Archive<'a> {
    pub fn open(rom: Reader<'a>, at: u32) -> Option<Self> {
        if rom.array(at)? != *b"SDAT" || rom.u16(at + 4)? != 0xFEFF {
            return None;
        }
        let size = rom.u32(at + 8)?;
        let data = Reader(rom.bytes(at, size as usize)?);
        let names = data.u32(0x10).filter(|at| *at != 0 && data.array(*at) == Some(*b"SYMB"));
        let (info, files) = (data.u32(0x18)?, data.u32(0x20)?);
        let valid = data.array(info)? == *b"INFO" && data.array(files)? == *b"FAT ";
        valid.then_some(Self { data, names, info, files })
    }

    fn within(self, block: u32, offset: u32) -> Option<u32> {
        block.checked_add(offset).filter(|at| (*at as usize) < self.data.0.len())
    }

    /// Where the block's table for one kind of thing is.
    fn table(self, block: u32, kind: Kind) -> Option<u32> {
        self.within(block, self.data.u32(block + 8 + kind as u32 * 4)?)
    }

    pub fn count(self, kind: Kind) -> u32 {
        self.table(self.info, kind).and_then(|at| self.data.u32(at)).unwrap_or(0).min(MAX_ENTRIES)
    }

    fn entry(self, block: u32, kind: Kind, index: u32, stride: u32) -> Option<u32> {
        let table = self.table(block, kind)?;
        if index >= self.data.u32(table)?.min(MAX_ENTRIES) {
            return None;
        }
        let offset = self.data.u32(table + 4 + index * stride)?;
        if offset == 0 { None } else { self.within(block, offset) }
    }

    /// Where an item is described, or `None` for an unused number.
    pub fn info(self, kind: Kind, index: u32) -> Option<u32> {
        self.entry(self.info, kind, index, 4)
    }

    /// The contents of an item's file, checked for the expected signature.
    pub fn file(self, info: u32, signature: &[u8; 4]) -> Option<Reader<'a>> {
        let id = u32::from(self.data.u16(info)?);
        if id >= self.data.u32(self.files + 8)? {
            return None;
        }
        let entry = self.files + 12 + id * 16;
        let file = self.data.bytes(self.data.u32(entry)?, self.data.u32(entry + 4)? as usize)?;
        file.starts_with(signature).then_some(Reader(file))
    }

    pub fn start(self, info: u32) -> Option<Start> {
        read_start(self.data, info + 4)
    }

    /// The four wave archives that a bank takes its samples from.
    pub fn wave_archives(self, bank: u32) -> Option<[u16; 4]> {
        let at = |i: u32| self.data.u16(bank + 4 + i * 2);
        Some([at(0)?, at(1)?, at(2)?, at(3)?])
    }

    fn text(self, at: u32) -> Option<String> {
        let bytes = self.data.0.get(at as usize..)?;
        let end = bytes.iter().take(LONGEST_NAME).position(|b| *b == 0)?;
        let text = String::from_utf8_lossy(&bytes[..end]).trim().to_owned();
        (!text.is_empty()).then_some(text)
    }

    pub fn name(self, kind: Kind, index: u32) -> Option<String> {
        // Sequence archives store a second offset, to the names inside them.
        let stride = if kind == Kind::SequenceArchive { 8 } else { 4 };
        self.text(self.entry(self.names?, kind, index, stride)?)
    }

    pub fn inner_name(self, archive: u32, index: u32) -> Option<String> {
        let block = self.names?;
        let table = self.table(block, Kind::SequenceArchive)?;
        if archive >= self.data.u32(table)?.min(MAX_ENTRIES) {
            return None;
        }
        let inner = self.within(block, self.data.u32(table + 8 + archive * 8)?)?;
        if inner == block || index >= self.data.u32(inner)?.min(MAX_ENTRIES) {
            return None;
        }
        let offset = self.data.u32(inner + 4 + index * 4)?;
        if offset == 0 { None } else { self.text(self.within(block, offset)?) }
    }
}

/// Songs in a sequence archive: where each begins and how to start it.
pub(super) fn sequence_list(file: Reader) -> Vec<Option<(u32, Start)>> {
    let count = file.u32(0x1C).unwrap_or(0).min(MAX_ENTRIES);
    let read = |i: u32| {
        let at = 0x20 + i * 12;
        let offset = file.u32(at)?;
        let start = read_start(file, at + 4)?;
        (offset != u32::MAX).then_some((offset, start))
    };
    (0..count).map(read).collect()
}

fn read_start(data: Reader, at: u32) -> Option<Start> {
    let [low, high, volume, priority, _, player] = data.array(at)?;
    Some(Start { bank: u16::from_le_bytes([low, high]), volume: volume.min(127), priority, player })
}
