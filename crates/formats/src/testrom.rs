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
