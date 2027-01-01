//! Finds the song table and mixer settings by the shape of the data, since every
//! game places them differently.

use std::collections::HashMap;

use super::SongHeader;
use crate::Candidate;
use crate::rom::Reader;

const ENTRY_SIZE: u32 = 8;
/// Games have at most a few dozen music players.
const MAX_PLAYERS: u16 = 64;
const MAX_SONGS: usize = 8192;
/// Zeroed entries tolerated in the middle of a table.
const MAX_GAP: usize = 16;

enum Entry {
    Song(SongHeader, u16),
    Placeholder(SongHeader, u16),
    Null,
    Invalid,
}

fn read_entry(rom: Reader, at: u32) -> Entry {
    let (Some(pointer), Some(player), Some(player2)) = (rom.u32(at), rom.u16(at + 4), rom.u16(at + 6)) else {
        return Entry::Invalid;
    };
    if pointer == 0 && player == 0 && player2 == 0 {
        return Entry::Null;
    }
    if player != player2 || player >= MAX_PLAYERS {
        return Entry::Invalid;
    }
    match rom.gba_offset(pointer).and_then(|header| SongHeader::read(rom, header)) {
        Some(header) if header.tracks.is_empty() => Entry::Placeholder(header, player),
        Some(header) => Entry::Song(header, player),
        None => Entry::Invalid,
    }
}

/// Reads entries until the table stops making sense. Zeroed entries are `None`.
pub(super) fn read_table(rom: Reader, start: u32) -> Vec<Option<(SongHeader, u16)>> {
    let mut entries = Vec::new();
    let mut last_song = 0;
    let mut gap = 0;
    let mut at = start;
    while entries.len() < MAX_SONGS {
        match read_entry(rom, at) {
            Entry::Song(header, player) => {
                entries.push(Some((header, player)));
                last_song = entries.len();
                gap = 0;
            }
            Entry::Placeholder(header, player) => {
                entries.push(Some((header, player)));
                gap = 0;
            }
            Entry::Null if gap < MAX_GAP => {
                entries.push(None);
                gap += 1;
            }
            Entry::Null | Entry::Invalid => break,
        }
        at += ENTRY_SIZE;
    }
    entries.truncate(last_song);
    entries
}

fn count_songs(entries: &[Option<(SongHeader, u16)>]) -> usize {
    entries.iter().flatten().filter(|(header, _)| !header.tracks.is_empty()).count()
}

pub(super) fn song_table_at(rom: Reader, offset: u32) -> Option<Candidate> {
    let songs = count_songs(&read_table(rom, offset));
    (offset.is_multiple_of(4) && songs > 0).then_some(Candidate { offset, songs, confidence: 1.0 })
}

pub(super) fn song_tables(rom: Reader) -> Vec<Candidate> {
    let mut runs: Vec<(u32, u32, usize)> = Vec::new();
    let size = rom.0.len() as u32;
    // Entries are 8 bytes but only 4-byte aligned, so scan both phases.
    for phase in [0, 4] {
        let mut at = phase;
        while at + ENTRY_SIZE <= size {
            if matches!(read_entry(rom, at), Entry::Null | Entry::Invalid) {
                at += ENTRY_SIZE;
                continue;
            }
            let entries = read_table(rom, at);
            let songs = count_songs(&entries);
            let length = entries.len().max(1) as u32 * ENTRY_SIZE;
            if songs >= 2 {
                runs.push((at, at + length, songs));
            }
            at += length;
        }
    }

    // Unrelated data just before a table can look like entries. The driver's code
    // refers to the real start several times, so prefer the most-referenced entry.
    let mut references: HashMap<u32, u32> = HashMap::new();
    if !runs.is_empty() {
        for word in rom.0.as_chunks().0 {
            let value = u32::from_le_bytes(*word);
            let Some(offset) = rom.gba_offset(value) else { continue };
            if runs.iter().any(|(start, end, _)| {
                (*start..*end).contains(&offset) && (offset - start).is_multiple_of(ENTRY_SIZE)
            }) {
                *references.entry(offset).or_default() += 1;
            }
        }
    }

    let mut candidates: Vec<Candidate> = runs
        .into_iter()
        .filter_map(|(start, end, songs)| {
            let best = references
                .iter()
                .filter(|(at, count)| (start..end).contains(*at) && **count >= 2)
                .max_by_key(|(at, count)| (**count, std::cmp::Reverse(**at)));
            let (offset, referenced) = best.map_or((start, false), |(at, _)| (*at, true));
            let songs = if offset == start { songs } else { count_songs(&read_table(rom, offset)) };
            let size_score = (songs as f32 / 50.0).min(1.0) * 0.5;
            let confidence = size_score + if referenced { 0.5 } else { 0.1 };
            (songs > 0).then_some(Candidate { offset, songs, confidence })
        })
        .collect();
    candidates.sort_by(|a, b| b.confidence.total_cmp(&a.confidence).then(b.songs.cmp(&a.songs)));
    candidates
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SoundMode {
    pub voices: u8,
    pub volume: u8,
    pub mix_rate: u32,
    pub reverb: u8,
}

const MIX_RATES: [u32; 12] =
    [5734, 7884, 10512, 13379, 15768, 18157, 21024, 26758, 31536, 36314, 40137, 42048];

/// The driver's own defaults, used when the game's settings can't be found.
const DEFAULT_MODE: SoundMode = SoundMode { voices: 8, volume: 15, mix_rate: 13379, reverb: 0 };

fn decode_mode(word: u32) -> Option<SoundMode> {
    let field = |shift: u32| (word >> shift & 0xF) as u8;
    let (voices, volume, rate, bits) = (field(8), field(12), field(16), field(20));
    let reverb = (word & 0xFF) as u8;
    let valid = word >> 24 == 0
        && (8..=11).contains(&bits)
        && (1..=12).contains(&rate)
        && (1..=12).contains(&voices)
        && volume > 0
        && (reverb == 0 || reverb & 0x80 != 0);
    valid.then(|| SoundMode {
        voices,
        volume,
        mix_rate: MIX_RATES[usize::from(rate) - 1],
        reverb: reverb & 0x7F,
    })
}

/// The game passes its settings to the driver as one packed constant. It sits in the
/// start-up routine's constants, next to RAM and ROM addresses, close to the code
/// that carries the driver's signature.
pub(super) fn sound_mode(rom: Reader) -> SoundMode {
    const SIGNATURE: u32 = 0x6873_6D53;
    const REACH: u32 = 0x4000;
    let word = |at: u32| rom.u32(at).unwrap_or(0);
    let last = (rom.0.len() as u32) & !3;
    let signatures = (0..last).step_by(4).filter(|at| word(*at) == SIGNATURE);
    for signature in signatures.take(64) {
        let range = signature.saturating_sub(REACH)..(signature + REACH).min(last);
        for at in range.step_by(4) {
            let Some(mode) = decode_mode(word(at)) else { continue };
            let nearby = || (at.saturating_sub(32)..at + 36).step_by(4).map(word);
            let ram = nearby().filter(|w| matches!(w >> 24, 0x02 | 0x03)).count();
            let code = nearby().filter(|w| rom.gba_offset(*w).is_some()).count();
            if ram >= 2 && code >= 1 {
                return mode;
            }
        }
    }
    DEFAULT_MODE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_packed_settings() {
        let mode = decode_mode(0x0094_C500).unwrap();
        assert_eq!(mode, SoundMode { voices: 5, volume: 12, mix_rate: 13379, reverb: 0 });
        assert_eq!(decode_mode(0x0094_C5B2).unwrap().reverb, 0x32);
        assert_eq!(decode_mode(0), None);
        assert_eq!(decode_mode(0x0800_1234), None);
    }
}
