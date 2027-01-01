//! Builds small artificial ROMs for tests, so no game data is needed.

use crate::gba;
use crate::snes::{rare, square};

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

/// Patterns, each with a stream of bytes for every voice it uses.
pub type SnesSong = Vec<Vec<Vec<u8>>>;

/// A made-up SNES game with a sound driver of Nintendo's kind. Of the driver there is
/// only the code by which it's recognised.
pub struct SnesCard {
    /// Like the first version, which differs in a few ways.
    pub early: bool,
    /// Sets of songs. Each song ends after its last pattern, or goes back to the start if `repeats`.
    pub sets: Vec<Vec<SnesSong>>,
    pub repeats: bool,
    /// As the driver keeps them.
    pub instruments: Vec<u8>,
    pub drums: Vec<u8>,
    /// Loads songs as EarthBound does, by lists of packs. Each set is then for one song.
    pub packed: bool,
}

impl SnesCard {
    pub const GATES: [u8; 8] = [0x32, 0x65, 0x7F, 0x98, 0xB2, 0xCB, 0xE5, 0xFC];
    pub const VELOCITIES: [u8; 16] =
        [0x19, 0x32, 0x4C, 0x65, 0x72, 0x7F, 0x8C, 0x98, 0xA5, 0xB2, 0xBF, 0xCB, 0xD8, 0xE5, 0xF2, 0xFC];
    const ENTRY: u16 = 0x800;
    const TABLES: u16 = 0xC00;
    const INSTRUMENTS: u16 = 0xD00;
    const DRUMS: u16 = 0xD80;
    const SAMPLES: u16 = 0x1000;
    /// Where the song list is.
    pub const SONGS: u16 = 0x2000;

    fn code(&self) -> Vec<u8> {
        let word = |at: u16| at.to_le_bytes();
        let [low, high] = word(Self::INSTRUMENTS);
        let [gates, velocities, pan, filters, registers, values] =
            [0, 8, 0x20, 0x40, 0x60, 0x68].map(|at| word(Self::TABLES + at));
        let (songs, songs_high) = (word(Self::SONGS - 2), word(Self::SONGS - 1));
        let mut code = vec![0x9F, 0x28, 0x07, 0xFD, 0xF6, gates[0], gates[1], 0xD5, 1, 2];
        code.extend([0xAE, 0x28, 0x0F, 0xFD, 0xF6, velocities[0], velocities[1]]);
        code.extend([0x8D, 0x08, 0xCF, 0x5D, 0x8D, 0x0F, 0xF5, filters[0], filters[1]]);
        code.extend([0xEB, 0x11, 0xF6, pan[0] + 1, pan[1], 0x80, 0xB6, pan[0], pan[1], 0xEB, 0x10, 0xCF]);
        if self.early {
            code.extend([0x8F, 2, 0x0C, 0x1C, 0xFD, 0xF6, songs[0], songs[1], 0xC4, 0x40]);
            code.extend([0xF6, songs_high[0], songs_high[1], 0xC4, 0x41]);
            code.extend([0x8D, 5, 0x8F, low, 0x14, 0x8F, high, 0x15, 0xCF]);
            let [low, high] = word(Self::DRUMS);
            code.extend([0x8D, 6, 0x8F, low, 0x14, 0x8F, high, 0x15, 0x3F]);
            code.extend([0xCD, 1, 0xF5, registers[0], registers[1], 0xFD, 0xF5, values[0], values[1], 0x3F]);
        } else {
            code.extend([0x1C, 0x5D, 0xF5, songs_high[0], songs_high[1]]);
            code.extend([0xFD, 0xF5, songs[0], songs[1], 0xDA, 0x40]);
            code.extend([0xCF, 0xDA, 0x14, 0x60, 0x98, low, 0x14, 0x98, high, 0x15]);
            code.extend([0xE8, (Self::SAMPLES >> 8) as u8, 0x8D, 0x5D, 0x3F, 0xE8, 0x60, 0x8D, 0x0C, 0x3F]);
        }
        code
    }

    fn songs(&self, songs: &[SnesSong]) -> Vec<u8> {
        let mut data = vec![0; songs.len() * 2];
        let here = |data: &Vec<u8>| (Self::SONGS + data.len() as u16).to_le_bytes();
        for (i, patterns) in songs.iter().enumerate() {
            let start = here(&data);
            data[i * 2..i * 2 + 2].copy_from_slice(&start);
            let list = data.len();
            data.resize(list + patterns.len() * 2, 0);
            if self.repeats {
                data.extend([0xFF, 0, start[0], start[1]]);
            }
            data.extend([0, 0]);
            for (n, voices) in patterns.iter().enumerate() {
                let at = here(&data);
                data[list + n * 2..list + n * 2 + 2].copy_from_slice(&at);
                let pointers = data.len();
                data.resize(pointers + 16, 0);
                for (v, stream) in voices.iter().enumerate() {
                    let at = here(&data);
                    data[pointers + v * 2..pointers + v * 2 + 2].copy_from_slice(&at);
                    data.extend(stream);
                }
            }
        }
        data
    }

    pub fn finish(&self) -> Vec<u8> {
        let mut tables = vec![0; 0x70];
        tables[..8].copy_from_slice(&Self::GATES);
        tables[8..24].copy_from_slice(&Self::VELOCITIES);
        for (i, pan) in tables[0x20..0x36].iter_mut().enumerate() {
            *pan = (i * 6).min(127) as u8;
        }
        tables[0x40] = 127;
        tables[0x48..0x50].copy_from_slice(&[10, 20, 30, 40, 50, 60, 70, 80]);
        tables[0x60..0x62].copy_from_slice(&[0x5D, 0x0C]);
        tables[0x68..0x6A].copy_from_slice(&[(Self::SAMPLES >> 8) as u8, 0x7F]);
        // A square wave that repeats, and a click that doesn't.
        let mut samples = vec![0x10, 0x10, 0x10, 0x10, 0x20, 0x10, 0x20, 0x10];
        samples.resize(0x10, 0);
        samples.extend([0xB3, 0x77, 0x77, 0x77, 0x77, 0x99, 0x99, 0x99, 0x99]);
        samples.resize(0x20, 0);
        samples.extend([0xA1, 0x70, 0, 0, 0, 0, 0, 0, 0]);

        let blocks = |list: &[(u16, Vec<u8>)]| {
            let mut data = Vec::new();
            for (at, bytes) in list.iter().filter(|(_, bytes)| !bytes.is_empty()) {
                data.extend((bytes.len() as u16).to_le_bytes());
                data.extend(at.to_le_bytes());
                data.extend(bytes);
            }
            data.extend([0, 0]);
            data.extend(Self::ENTRY.to_le_bytes());
            data
        };
        let mut uploads = vec![blocks(&[
            (Self::ENTRY, self.code()),
            (Self::TABLES, tables),
            (Self::INSTRUMENTS, self.instruments.clone()),
            (Self::DRUMS, self.drums.clone()),
            (Self::SAMPLES, samples),
            (Self::SONGS, self.sets.first().map_or(Vec::new(), |songs| self.songs(songs))),
        ])];
        uploads.extend(self.sets.iter().skip(1).map(|songs| blocks(&[(Self::SONGS, self.songs(songs))])));

        if self.packed {
            // Lists of packs are only trusted if they are long enough.
            uploads.resize(uploads.len().max(8), blocks(&[(0x7000, vec![1])]));
        }
        let mut rom = vec![0xEA; 0x8000];
        let mut packs = Vec::new();
        for (i, upload) in uploads.iter().enumerate() {
            let address = 0x8000 + (rom.len() % 0x8000) as u16;
            let bank = (rom.len() / 0x8000) as u8;
            let [low, high] = address.to_le_bytes();
            if self.packed {
                packs.extend([bank | 0x80, low, high]);
                // Packs end without saying where the driver starts.
                rom.extend(&upload[..upload.len() - 2]);
                continue;
            }
            // The game points at each one before sending it.
            let code = [0xA9, low, 0x85, 0, 0xA9, high, 0x85, 1, 0xA9, bank, 0x85, 2];
            rom[0x100 + i * 16..][..12].copy_from_slice(&code);
            rom.extend(upload);
        }
        if self.packed {
            // Song 1 loads the driver, and the others only what differs.
            let songs = (0..self.sets.len() as u8).flat_map(|i| [0xFF, 0xFF, i]);
            let list: Vec<u8> = songs.chain(packs).collect();
            rom[0x100..0x100 + list.len()].copy_from_slice(&list);
        }
        rom.resize(rom.len().next_multiple_of(0x8000), 0);
        rom[0x7FC0..0x7FE0].fill(0);
        rom[0x7FC0..0x7FD5].copy_from_slice(b"TEST CARD            ");
        rom[0x7FDC..0x7FE0].copy_from_slice(&[0x34, 0x12, 0xCB, 0xED]);
        rom
    }
}

/// A made-up SNES game with a sound driver of Square's kind, which is only its tables.
/// Instrument 0x20 is a looped square wave of 16 samples, and instrument 0 a click that
/// is always there.
pub struct SquareCard {
    /// Each is the data of up to eight voices.
    pub songs: Vec<Vec<Vec<u8>>>,
    /// What the address of the first voice's data is taken to be.
    pub base: u16,
}

impl SquareCard {
    /// Ticks for each of the lengths a note can have.
    pub const LENGTHS: [u8; 14] = [192, 96, 64, 72, 48, 32, 36, 24, 16, 12, 8, 6, 4, 3];
    /// For octave 4, from C.
    const PITCHES: [u16; 12] =
        [0x0879, 0x08FA, 0x0983, 0x0A14, 0x0AAD, 0x0B50, 0x0BFC, 0x0CB2, 0x0D74, 0x0E41, 0x0F1A, 0x1000];

    fn block(place: u16) -> Vec<u8> {
        let mut data = Vec::new();
        let mut put = |at: u16, bytes: &[u8]| {
            let start = usize::from(at - place);
            data.resize(data.len().max(start + bytes.len()), 0);
            data[start..start + bytes.len()].copy_from_slice(bytes);
        };
        match place {
            square::ENTRY => {
                put(square::PITCHES, &Self::PITCHES.map(u16::to_le_bytes).concat());
                put(square::FILTERS, &[127, 0, 0, 0, 0, 0, 0, 0, 10, 20, 30, 40, 50, 60, 70, 80]);
                put(square::LENGTHS, &Self::LENGTHS);
                put(square::COMMANDS, &square::ARGUMENTS);
            }
            0x4800 => put(place, &[0xA1, 0x70, 0, 0, 0, 0, 0, 0, 0]),
            square::FIXED_SAMPLES => put(place, &[0x00, 0x48, 0x00, 0x48]),
            square::FIXED_ENVELOPES => put(place, &[0xFF, 0xF2]),
            _ => put(place, &[0, 0]),
        }
        data
    }

    fn song(&self, voices: &[Vec<u8>]) -> Vec<u8> {
        let mut starts = Vec::new();
        let mut at = self.base;
        for voice in voices {
            starts.push(at);
            at = at.wrapping_add(voice.len() as u16);
        }
        starts.resize(8, at);
        let header = [self.base, at].into_iter().chain(starts.iter().copied()).chain(starts.iter().copied());
        header.flat_map(u16::to_le_bytes).chain(voices.concat()).collect()
    }

    pub fn finish(&self) -> Vec<u8> {
        const BANK: usize = 0x10000;
        let mut rom = vec![0; BANK];
        rom[0xFFC0..0xFFD5].copy_from_slice(b"SQUARE CARD          ");
        rom[0xFFDC..0xFFE0].copy_from_slice(&[0x34, 0x12, 0xCB, 0xED]);
        rom.extend([0; 12]);
        rom.extend(square::BLOCKS.map(u16::to_le_bytes).concat());
        let add = |rom: &mut Vec<u8>, data: &[u8]| {
            let at = rom.len();
            rom.extend((data.len() as u16).to_le_bytes());
            rom.extend(data);
            // As the console sees it.
            [at as u8, (at >> 8) as u8, 0xC0 | (at >> 16) as u8]
        };
        for (i, place) in square::BLOCKS.into_iter().enumerate() {
            let [low, high, _] = add(&mut rom, &Self::block(place));
            rom[BANK + i * 2..][..2].copy_from_slice(&[low, high]);
        }
        let wave = add(&mut rom, &[0xB3, 0x77, 0x77, 0x77, 0x77, 0x99, 0x99, 0x99, 0x99]);
        let songs: Vec<_> = self.songs.iter().map(|voices| add(&mut rom, &self.song(voices))).collect();
        rom.push(songs.len() as u8);
        rom.extend(wave);
        // Where it loops, its tuning and its envelope.
        rom.extend([0, 0, 0, 0, 0xFF, 0xE0]);
        rom.extend(songs.concat());
        for _ in &songs {
            rom.push(1);
            rom.extend([0; 31]);
        }
        rom.resize(rom.len().next_multiple_of(BANK), 0);
        rom
    }
}

/// A made-up SNES game with a sound driver of Rare's kind, which is only its tables.
/// Sample 1 is a looped square wave of 16 samples that is always there, and sample 2 a
/// click that every song loads.
pub struct RareCard {
    /// Each is the data of up to eight voices.
    pub songs: Vec<Vec<Vec<u8>>>,
}

impl RareCard {
    /// Where the data of a song's first voice goes.
    pub const START: u16 = rare::SONG + 18;
    /// The tempo of 120 beats a minute, which every song starts with.
    const TEMPO: u8 = 205;

    /// The chip's pitch for each semitone, from 1.
    pub fn pitch(semitone: u8) -> u16 {
        (4096.0 * ((f64::from(semitone) - 37.0) / 12.0).exp2()).min(16_383.0) as u16
    }

    fn song(voices: &[Vec<u8>]) -> Vec<u8> {
        // Voices that aren't used end at once.
        let voices: Vec<&[u8]> = (0..8).map(|i| voices.get(i).map_or(&[0][..], Vec::as_slice)).collect();
        let starts = voices.iter().scan(Self::START, |at, voice| {
            let start = *at;
            *at += voice.len() as u16;
            Some(start)
        });
        let mut data: Vec<u8> = starts.flat_map(u16::to_le_bytes).collect();
        data.extend([Self::TEMPO, 0]);
        data.extend(voices.concat());
        let header = [data.len() as u16, rare::SONG];
        header.into_iter().flat_map(u16::to_le_bytes).chain(data).collect()
    }

    pub fn finish(&self) -> Vec<u8> {
        const BANK: usize = 0x10000;
        let mut rom = vec![0; BANK * 2];
        rom[0xFFC0..0xFFD5].copy_from_slice(b"RARE CARD            ");
        rom[0xFFDC..0xFFE0].copy_from_slice(&[0x34, 0x12, 0xCB, 0xED]);
        let mut put = |at: u16, bytes: &[u8]| {
            rom[BANK + usize::from(at)..][..bytes.len()].copy_from_slice(bytes);
        };
        // As the console sees it.
        let address = |at: u16| [at as u8, (at >> 8) as u8, 0xC1];
        put(rare::COMMANDS - rare::DRIVER, &rare::HANDLERS.map(u16::to_le_bytes).concat());
        let pitches: Vec<u8> = (1..=61).flat_map(|i| Self::pitch(i).to_le_bytes()).collect();
        put(rare::FIRST_PITCH + 2 - rare::DRIVER, &pitches);

        let tables = [
            (&rare::FIND_SONG[..], 0x2000),
            (&rare::FIND_LIST[..], 0x2400),
            (&rare::FIND_SHARED[..], 0x2800),
            (&rare::FIND_SAMPLE[..], 0x2C00),
        ];
        for (i, (code, table)) in (0..).zip(tables) {
            let mut parts = address(table).into_iter();
            let byte = |c: &u16| if *c == rare::ANY { parts.next().unwrap_or(0) } else { *c as u8 };
            put(0x1000 + i * 0x20, &code.iter().map(byte).collect::<Vec<_>>());
        }
        put(0x2800, &[1, 0, 0xFF, 0xFF]);
        put(0x3400, &[2, 0, 0xFF, 0xFF]);
        put(0x2C03, &[address(0x3000), address(0x3020)].concat());
        put(0x3000, &[0, 0, 9, 0, 0xB3, 0x77, 0x77, 0x77, 0x77, 0x99, 0x99, 0x99, 0x99]);
        put(0x3020, &[0, 0, 9, 0, 0xA1, 0x70, 0, 0, 0, 0, 0, 0, 0]);
        let mut at = 0x4000;
        for (i, voices) in (0..).zip(&self.songs) {
            let song = Self::song(voices);
            put(0x2000 + i * 3, &address(at));
            put(0x2400 + i * 2, &0x3400u16.to_le_bytes());
            put(at, &song);
            at += song.len() as u16;
        }
        rom
    }
}
