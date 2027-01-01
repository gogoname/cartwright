//! Builds small artificial ROMs for tests, so no game data is needed.

use crate::gba;

pub const BASE: u32 = 0x0800_0000;

pub struct TestRom {
    pub data: Vec<u8>,
    songs: Vec<u32>,
}

impl Default for TestRom {
    fn default() -> Self {
        let mut data = vec![0; 0x200];
        data[3] = 0xEA;
        data[0xA0..0xA8].copy_from_slice(b"TESTGAME");
        data[0xAC..0xB0].copy_from_slice(b"ATSE");
        data[0xB2] = 0x96;
        debug_assert!(gba::is_rom(&data));
        Self { data, songs: Vec::new() }
    }
}

impl TestRom {
    /// Address the next aligned item will get.
    pub fn next(&self) -> u32 {
        BASE + self.data.len().next_multiple_of(4) as u32
    }

    pub fn add(&mut self, bytes: &[u8]) -> u32 {
        let address = self.next();
        self.data.resize((address - BASE) as usize, 0);
        self.data.extend_from_slice(bytes);
        address
    }

    pub fn words(&mut self, words: &[u32]) -> u32 {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        self.add(&bytes)
    }

    pub fn sample(&mut self, rate: u32, loop_start: Option<u32>, pcm: &[i8]) -> u32 {
        let flags = if loop_start.is_some() { 0x4000_0000 } else { 0 };
        let address = self.words(&[flags, rate * 1024, loop_start.unwrap_or(0), pcm.len() as u32]);
        self.data.extend(pcm.iter().map(|s| *s as u8));
        address
    }

    pub fn song(&mut self, voices: u32, reverb: u8, tracks: &[u32]) -> u32 {
        let mut words = vec![u32::from_le_bytes([tracks.len() as u8, 0, 10, reverb]), voices];
        words.extend_from_slice(tracks);
        let address = self.words(&words);
        self.songs.push(address);
        address
    }

    /// Writes the song table and the code references that point to it.
    pub fn finish(mut self) -> Vec<u8> {
        let entries: Vec<u32> = self.songs.iter().flat_map(|s| [*s, 0]).collect();
        self.add(&[0xFF; 16]);
        let table = self.words(&entries);
        self.words(&[u32::MAX, u32::MAX, table, 1, table, 1, table]);
        self.data
    }
}

/// One 12-byte voice.
pub fn voice(kind: u8, key: u8, length: u8, pan: u8, argument: u32, envelope: [u8; 4]) -> Vec<u8> {
    let mut bytes = vec![kind, key, length, pan];
    bytes.extend_from_slice(&argument.to_le_bytes());
    bytes.extend_from_slice(&envelope);
    bytes
}

/// Builds an artificial DS ROM with one bank, one wave archive and the given songs.
#[derive(Default)]
pub struct TestCard {
    /// Whole SSEQ command streams, played with bank 0.
    pub songs: Vec<Vec<u8>>,
    /// Stored samples: 12 bytes of header, then data.
    pub waves: Vec<Vec<u8>>,
    /// Kind, then the bytes describing the instrument.
    pub instruments: Vec<(u8, Vec<u8>)>,
    pub names: Vec<&'static str>,
}

/// A stored 16-bit sample at 8 kHz (timer 2095), looped from `loop_start` if given.
pub fn wave16(loop_start: Option<u16>, pcm: &[i16]) -> Vec<u8> {
    let start = loop_start.unwrap_or(0) / 2;
    let mut out = vec![1, u8::from(loop_start.is_some())];
    out.extend([8000u16, 2095, start].map(u16::to_le_bytes).concat());
    out.extend((pcm.len() as u32 / 2 - u32::from(start)).to_le_bytes());
    out.extend(pcm.iter().flat_map(|s| s.to_le_bytes()));
    out
}

/// One sound: wave or duty number, root key, then attack, decay, sustain, release.
pub fn sound(number: u16, root: u8, envelope: [u8; 4], pan: u8) -> Vec<u8> {
    let [low, high] = number.to_le_bytes();
    [&[low, high, 0, 0, root][..], &envelope, &[pan]].concat()
}

fn block(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = [&id[..], &(body.len() as u32 + 8).to_le_bytes(), body].concat();
    out.resize(out.len().next_multiple_of(4), 0);
    out
}

fn file(id: &[u8; 4], body: Vec<u8>) -> Vec<u8> {
    let size = (body.len() as u32 + 16).to_le_bytes();
    [&id[..], &[0xFF, 0xFE, 0, 1], &size, &[16, 0, 1, 0], &body].concat()
}

impl TestCard {
    pub fn finish(&self) -> Vec<u8> {
        // Files, in the order: songs, bank, wave archive. `DATA` begins at 16.
        let list = |items: &[Vec<u8>], entry: &dyn Fn(usize, u32) -> u32| {
            let mut at = 0x3C + items.len() as u32 * 4;
            let mut head = [&[0u8; 32][..], &(items.len() as u32).to_le_bytes()].concat();
            for (i, item) in items.iter().enumerate() {
                head.extend(entry(i, at).to_le_bytes());
                at += item.len() as u32;
            }
            block(b"DATA", &[head, items.concat()].concat())
        };
        let mut files: Vec<Vec<u8>> = self
            .songs
            .iter()
            .map(|song| file(b"SSEQ", block(b"DATA", &[&0x1Cu32.to_le_bytes()[..], song].concat())))
            .collect();
        let bodies: Vec<Vec<u8>> = self.instruments.iter().map(|(_, body)| body.clone()).collect();
        let entry = |i: usize, at: u32| u32::from(self.instruments[i].0) | at << 8;
        files.push(file(b"SBNK", list(&bodies, &entry)));
        files.push(file(b"SWAR", list(&self.waves, &|_, at| at)));

        // Three lists have entries: sequences, banks and wave archives.
        let count = self.songs.len() as u32;
        let record = |i: u32| -> Vec<u8> {
            let id = i.to_le_bytes();
            if i < count {
                [&id[..], &[0, 0, 100, 64, 64, 1, 0, 0]].concat()
            } else {
                [&id[..], &[0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]].concat()
            }
        };
        let tables = |items: [Vec<Vec<u8>>; 3]| {
            let (mut offsets, mut body) = (Vec::new(), Vec::new());
            let empty = 8 + 32 + 24;
            for kind in 0..8 {
                let items = match kind {
                    0 => &items[0],
                    2 => &items[1],
                    3 => &items[2],
                    _ => {
                        offsets.extend((empty as u32).to_le_bytes());
                        continue;
                    }
                };
                let start = empty + 4 + body.len();
                offsets.extend((start as u32).to_le_bytes());
                body.extend((items.len() as u32).to_le_bytes());
                let mut at = start + 4 + items.len() * 4;
                for item in items {
                    body.extend((at as u32).to_le_bytes());
                    at += item.len();
                }
                body.extend(items.concat());
                body.resize(body.len().next_multiple_of(4), 0);
            }
            [offsets, vec![0; 28], body].concat()
        };
        let info = tables([(0..count).map(record).collect(), vec![record(count)], vec![record(count + 1)]]);
        let info = block(b"INFO", &info);
        let names: Vec<Vec<u8>> = self.names.iter().map(|n| [n.as_bytes(), &[0]].concat()).collect();
        let symb = block(b"SYMB", &tables([names, Vec::new(), Vec::new()]));
        let symb_at = 0x40u32;
        let info_at = symb_at + symb.len() as u32;
        let fat_at = info_at + info.len() as u32;
        let mut at = fat_at + 12 + files.len() as u32 * 16;
        let mut fat = (files.len() as u32).to_le_bytes().to_vec();
        for file in &mut files {
            file.resize(file.len().next_multiple_of(4), 0);
            fat.extend([at, file.len() as u32, 0, 0].map(u32::to_le_bytes).concat());
            at += file.len() as u32;
        }
        let mut sdat = b"SDAT\xFF\xFE\0\x01".to_vec();
        sdat.extend(
            [at, 0x0004_0040, symb_at, symb.len() as u32, info_at, info.len() as u32, fat_at]
                .map(u32::to_le_bytes)
                .concat(),
        );
        sdat.resize(0x40, 0);
        for part in [symb, info, block(b"FAT ", &fat), files.concat()] {
            sdat.extend(part);
        }
        let mut rom = vec![0; 0x200];
        rom[..12].copy_from_slice(b"TEST CARD\0\0\0");
        rom[12..16].copy_from_slice(b"ATST");
        rom[0x15C..0x15E].copy_from_slice(&0xCF56u16.to_le_bytes());
        rom.extend(sdat);
        rom
    }
}
