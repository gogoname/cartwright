//! Reads voice groups (instrument banks), key splits, drum kits and samples.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use cartwright_core::{
    Bank, BankId, Envelope, Instrument, InstrumentId, InstrumentOrigin, Sample, SampleId, Source, Zone,
};

use crate::rom::Reader;

const VOICE_SIZE: u32 = 12;
const KEY_SPLIT: u8 = 0x40;
const DRUM_KIT: u8 = 0x80;

type Voice = [u8; VOICE_SIZE as usize];

#[derive(Default)]
pub(super) struct Loaded {
    pub instruments: BTreeMap<InstrumentId, Instrument>,
    pub banks: BTreeMap<BankId, Bank>,
    /// Bank for each voice group offset.
    pub bank_ids: HashMap<u32, BankId>,
    pub samples: BTreeMap<SampleId, Sample>,
}

pub(super) struct VoiceLoader<'a> {
    rom: Reader<'a>,
    /// Programs the songs select in each voice group.
    selected: BTreeMap<u32, BTreeSet<u16>>,
    /// Keys played on each voice. Games repeat voices across groups, so identical
    /// bytes count as one instrument.
    keys: HashMap<Voice, BTreeSet<u8>>,
    sample_ids: HashMap<u32, Option<SampleId>>,
    instrument_ids: HashMap<Voice, Option<InstrumentId>>,
    out: Loaded,
}

fn is_nested(kind: u8) -> bool {
    kind & (KEY_SPLIT | DRUM_KIT) != 0
}

impl<'a> VoiceLoader<'a> {
    pub fn new(rom: Reader<'a>) -> Self {
        Self {
            rom,
            selected: BTreeMap::new(),
            keys: HashMap::new(),
            sample_ids: HashMap::new(),
            instrument_ids: HashMap::new(),
            out: Loaded::default(),
        }
    }

    pub fn add_bank(&mut self, bank: u32) {
        self.selected.entry(bank).or_default();
    }

    pub fn mark_selected(&mut self, bank: u32, program: u16) {
        self.selected.entry(bank).or_default().insert(program);
    }

    pub fn mark_used(&mut self, bank: u32, program: u16, key: u8) {
        if let Some(voice) = self.voice(bank, program.into()) {
            self.keys.entry(voice).or_default().insert(key);
        }
    }

    fn voice(&self, group: u32, index: u32) -> Option<Voice> {
        self.rom.array(group.checked_add(index * VOICE_SIZE)?)
    }

    pub fn load(mut self, warnings: &mut Vec<String>) -> Loaded {
        let groups = std::mem::take(&mut self.selected);
        let starts: Vec<u32> = groups.keys().copied().collect();
        for (n, (group, selected)) in groups.into_iter().enumerate() {
            // Groups don't store their size. Unselected voices are kept only up to
            // where the next group begins.
            let next = starts.get(n + 1).copied().unwrap_or(u32::MAX);
            let mut programs = BTreeMap::new();
            for program in 0..128u16 {
                let address = group + u32::from(program) * VOICE_SIZE;
                let wanted = selected.contains(&program);
                if !wanted && address >= next {
                    continue;
                }
                match self.instrument(address, &starts) {
                    Some(id) => {
                        programs.insert(program, id);
                    }
                    None if wanted => warnings.push(format!(
                        "Instrument {program} of the bank at {group:#x} is used but could not be read"
                    )),
                    None => {}
                }
            }
            let id = BankId(n as u32);
            self.out.bank_ids.insert(group, id);
            self.out.banks.insert(id, Bank { name: format!("Bank {n:03}"), programs, address: Some(group) });
        }
        self.out
    }

    fn instrument(&mut self, address: u32, boundaries: &[u32]) -> Option<InstrumentId> {
        let voice: Voice = self.rom.array(address)?;
        if let Some(known) = self.instrument_ids.get(&voice) {
            return *known;
        }
        let zones = match voice[0] {
            KEY_SPLIT => self.key_split(&voice),
            DRUM_KIT => self.drum_kit(&voice, boundaries),
            kind if is_nested(kind) => Vec::new(),
            _ => self.zone(&voice, 0, 127).into_iter().collect(),
        };
        let id = (!zones.is_empty()).then(|| {
            let id = InstrumentId(self.out.instruments.len() as u32);
            let name = format!("{} {:03}", self.describe(voice[0], &zones[0]), id.0);
            let origin = Some(InstrumentOrigin { address, bytes: voice.to_vec() });
            self.out.instruments.insert(id, Instrument { name, zones, origin });
            id
        });
        self.instrument_ids.insert(voice, id);
        id
    }

    fn describe(&self, kind: u8, zone: &Zone) -> &'static str {
        match (kind, &zone.source) {
            (KEY_SPLIT, _) => "Multi-sample",
            (DRUM_KIT, _) => "Drum kit",
            (_, Source::Sample { .. }) => "Sampled",
            (_, Source::Square { .. } | Source::Pulse { .. }) => "Square",
            (_, Source::Wave { .. }) => "Wave",
            (_, Source::Noise { .. } | Source::Hiss { .. }) => "Noise",
        }
    }

    fn sub_group(&self, voice: &Voice) -> Option<u32> {
        self.rom.gba_offset(word(voice, 4)).filter(|at| at.is_multiple_of(4))
    }

    /// A 128-entry table maps each key to a voice of another group.
    fn key_split(&mut self, voice: &Voice) -> Vec<Zone> {
        let table = self.rom.gba_offset(word(voice, 8)).and_then(|at| self.rom.bytes(at, 128));
        let (Some(group), Some(table)) = (self.sub_group(voice), table) else { return Vec::new() };
        let mut zones = Vec::new();
        let mut low = 0;
        for run in table.chunk_by(|a, b| a == b) {
            let high = low + run.len() as u8 - 1;
            if run[0] < 128
                && let Some(sub) = self.voice(group, run[0].into())
                && let Some(zone) = self.zone(&sub, low, high)
            {
                zones.push(zone);
            }
            low = high + 1;
        }
        zones
    }

    /// Each key has its own voice. Kits usually fill only part of the keyboard and
    /// the rest is unrelated data, so read outwards from the keys songs play.
    fn drum_kit(&mut self, voice: &Voice, boundaries: &[u32]) -> Vec<Zone> {
        let Some(group) = self.sub_group(voice) else { return Vec::new() };
        let address = |key: u8| group + u32::from(key) * VOICE_SIZE;
        let used = self.keys.get(voice).cloned().unwrap_or_default();
        let seeds = if used.is_empty() { BTreeSet::from([36, 38, 42, 60]) } else { used.clone() };
        let mut found: BTreeMap<u8, Zone> = BTreeMap::new();
        for seed in seeds {
            if found.contains_key(&seed) {
                continue;
            }
            let Some(zone) = self.drum(group, seed) else { continue };
            found.insert(seed, zone);
            for key in seed + 1..128 {
                if found.contains_key(&key) || boundaries.contains(&address(key)) {
                    break;
                }
                let Some(zone) = self.drum(group, key) else { break };
                found.insert(key, zone);
            }
            for key in (0..seed).rev() {
                if found.contains_key(&key) || boundaries.contains(&address(key + 1)) {
                    break;
                }
                let Some(zone) = self.drum(group, key) else { break };
                found.insert(key, zone);
            }
        }
        let mut zones: Vec<Zone> = found.into_values().collect();
        trim_padding(&mut zones, &used);
        zones
    }

    fn drum(&mut self, group: u32, key: u8) -> Option<Zone> {
        let voice = self.voice(group, key.into())?;
        let mut zone = self.zone(&voice, key, key)?;
        zone.fixed_key = Some(voice[1]);
        // Bit 7 enables the pan; 0xC0 is centre.
        zone.pan = (voice[3] & 0x80 != 0).then(|| ((i32::from(voice[3]) - 0xC0).clamp(-64, 63)) as i8);
        Some(zone)
    }

    fn zone(&mut self, voice: &Voice, key_low: u8, key_high: u8) -> Option<Zone> {
        let kind = voice[0];
        if is_nested(kind) || voice[1] > 127 {
            return None;
        }
        let [attack, decay, sustain, release] = [voice[8], voice[9], voice[10], voice[11]];
        let argument = word(voice, 4);
        let source = match kind & 7 {
            0 => Source::Sample {
                sample: self.sample(self.rom.gba_offset(argument)?)?,
                fixed_rate: kind & 0x08 != 0,
                reverse: kind & 0x10 != 0,
            },
            1 | 2 if argument < 4 => {
                Source::Square { duty: argument as u8, sweep: (kind & 7 == 1).then_some(voice[3]) }
            }
            3 => Source::Wave { steps: self.rom.array(self.rom.gba_offset(argument)?)? },
            4 if argument < 2 => Source::Noise { short: argument == 1 },
            _ => return None,
        };
        let envelope = if kind & 7 == 0 {
            Envelope::Mp2k { attack, decay, sustain, release }
        } else {
            if attack > 15 || decay > 15 || sustain > 15 || release > 15 {
                return None;
            }
            Envelope::Psg { attack, decay, sustain, release }
        };
        Some(Zone {
            key_low,
            key_high,
            velocity_low: 0,
            velocity_high: 127,
            fixed_key: None,
            root_key: None,
            rate: None,
            pan: None,
            source,
            envelope,
            hardware_length: if kind & 7 == 0 { 0 } else { voice[2] },
        })
    }

    fn sample(&mut self, at: u32) -> Option<SampleId> {
        if let Some(known) = self.sample_ids.get(&at) {
            return *known;
        }
        let id = read_sample(self.rom, at).map(|mut sample| {
            let id = SampleId(self.out.samples.len() as u32);
            sample.name = format!("Sample {:03}", id.0);
            self.out.samples.insert(id, sample);
            id
        });
        self.sample_ids.insert(at, id);
        id
    }
}

/// Games fill a kit's unused keys with one repeated placeholder. Drops such runs
/// from both ends, unless a song plays them.
fn trim_padding(zones: &mut Vec<Zone>, used: &BTreeSet<u8>) {
    const SHORTEST_RUN: usize = 4;
    let same = |a: &Zone, b: &Zone| {
        (&a.source, a.envelope, a.fixed_key, a.pan) == (&b.source, b.envelope, b.fixed_key, b.pan)
    };
    let run = |zones: &mut dyn Iterator<Item = &Zone>| {
        let Some(first) = zones.next() else { return 0 };
        if used.contains(&first.key_low) {
            return 0;
        }
        let length = 1 + zones.take_while(|z| same(first, z) && !used.contains(&z.key_low)).count();
        if length >= SHORTEST_RUN { length } else { 0 }
    };
    let end = run(&mut zones.iter().rev());
    zones.truncate(zones.len() - end);
    let start = run(&mut zones.iter());
    zones.drain(..start);
}

fn word(voice: &Voice, at: usize) -> u32 {
    u32::from_le_bytes([voice[at], voice[at + 1], voice[at + 2], voice[at + 3]])
}

fn read_sample(rom: Reader, at: u32) -> Option<Sample> {
    let (kind, status) = (rom.u16(at)?, rom.u16(at + 2)?);
    let (pitch, loop_start, size) = (rom.u32(at + 4)?, rom.u32(at + 8)?, rom.u32(at + 12)?);
    // Pitch is the sample rate at middle C, times 1024.
    let rate = f64::from(pitch) / 1024.0;
    let looped = status & 0x4000 != 0;
    let plausible = at.is_multiple_of(4)
        && kind <= 1
        && status & !0xC000 == 0
        && size > 0
        && (100.0..=400_000.0).contains(&rate)
        && (!looped || loop_start < size);
    if !plausible {
        return None;
    }
    let pcm: Arc<[i16]> = if kind == 1 {
        decompress(rom, at + 16, size as usize)?.into()
    } else {
        rom.bytes(at + 16, size as usize)?.iter().map(|b| i16::from(*b as i8) << 8).collect()
    };
    Some(Sample {
        name: String::new(),
        rate,
        root_key: 60,
        loop_start: looped.then_some(loop_start),
        address: Some(at),
        pcm,
    })
}

/// Game Freak's compression: blocks of 33 bytes hold 64 samples, as one starting
/// value and 63 four-bit indices into a table of differences.
fn decompress(rom: Reader, at: u32, size: usize) -> Option<Vec<i16>> {
    const DIFFERENCES: [i8; 16] = [0, 1, 4, 9, 16, 25, 36, 49, -64, -49, -36, -25, -16, -9, -4, -1];
    let blocks = rom.bytes(at, size.div_ceil(64) * 33)?;
    let mut pcm = Vec::with_capacity(size + 64);
    for block in blocks.as_chunks::<33>().0 {
        let mut level = block[0] as i8;
        pcm.push(i16::from(level) << 8);
        // The first byte's high half is padding.
        let indices = block[1..].iter().flat_map(|b| [b >> 4, b & 15]).skip(1);
        for index in indices {
            level = level.wrapping_add(DIFFERENCES[usize::from(index)]);
            pcm.push(i16::from(level) << 8);
        }
    }
    pcm.truncate(size);
    Some(pcm)
}
