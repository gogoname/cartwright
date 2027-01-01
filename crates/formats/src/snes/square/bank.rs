//! Instruments: each is one sample, with a tuning and the chip's envelope settings.

use std::collections::{BTreeMap, BTreeSet};

use cartwright_core::{
    Bank, BankId, Envelope, Instrument, InstrumentId, InstrumentOrigin, Sample, SampleId, Source, Zone,
};

use super::sequence::NOISE;
use super::{FIXED, FIXED_COUNT, FIXED_SAMPLES, Game};
use crate::rom::Reader;
use crate::snes::brr;
use crate::snes::upload::Memory;

const CHIP_RATE: f64 = 32_000.0;
/// The key at which samples play at the chip's own rate, if they need no tuning.
const ROOT_KEY: u8 = 69;
/// Anywhere will do for decoding a sample.
const SCRATCH: u16 = 0x1000;

/// Changes the pitch by a fraction: 0x80 and up lowers it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Tuning {
    pub coarse: u8,
    pub fine: u8,
}

impl Tuning {
    pub fn detuned(self, by: u8) -> Self {
        Self { coarse: self.coarse.wrapping_add(by), ..self }
    }

    /// The driver's own sum, with a slip of its own in the `fine` part. The driver only
    /// keeps the low 16 bits.
    pub fn pitch(self, base: u16, octave: u8) -> u32 {
        let part = (u32::from(base) * u32::from(self.coarse)) >> 8;
        let part = part + (((part >> 8) * u32::from(self.fine)) >> 8);
        let pitch = if self.coarse < 0x80 { part + u32::from(base) } else { part };
        if octave > 4 { pitch << (octave - 4).min(16) } else { pitch >> (4 - octave) }
    }

    /// How much faster this makes a sample, as the driver really plays it.
    pub fn ratio(self) -> f64 {
        let part = f64::from(self.coarse) / 256.0 * (1.0 + f64::from(self.fine) / 65_536.0);
        if self.coarse < 0x80 { 1.0 + part } else { part }
    }
}

#[derive(Default)]
pub(super) struct Loaded {
    pub instruments: BTreeMap<InstrumentId, Instrument>,
    pub banks: BTreeMap<BankId, Bank>,
    pub samples: BTreeMap<SampleId, Sample>,
}

/// Reads every instrument, and makes the noises that songs use out of them.
pub(super) fn load(rom: Reader, game: &Game, noises: &BTreeSet<u16>) -> Loaded {
    let mut loaded = Loaded::default();
    let mut programs = BTreeMap::new();
    for (number, offset) in (1..).zip(&game.samples) {
        let Some(length) = rom.u16(*offset) else { continue };
        let mut memory = Memory::new();
        memory.place(rom, SCRATCH, offset + 2, length);
        let index = u32::from(number) - 1;
        let turn = rom.u16(game.loops + index * 2).filter(|turn| *turn < length).unwrap_or(0);
        loaded.add(rom, game, number, &memory, [SCRATCH, SCRATCH + turn]);
    }
    for number in 0..FIXED_COUNT {
        let entry = FIXED_SAMPLES + number * 4;
        let places = [0, 2].map(|i| game.memory.u16(entry + i));
        loaded.add(rom, game, FIXED + number, &game.memory, places);
    }
    for id in loaded.instruments.keys() {
        programs.insert(id.0 as u16, *id);
    }
    for program in noises {
        let speed = (program >> 8 & 0x1F) as u8;
        let id = InstrumentId(0x1000 + u32::from(program & !NOISE));
        let zone = zone(Source::Hiss { speed }, game.envelope(rom, program & 0xFF));
        let name = format!("Noise {speed} {:03}", program & 0xFF);
        loaded.instruments.insert(id, Instrument { name, zones: vec![zone], origin: None });
        programs.insert(*program, id);
    }
    let bank = Bank { name: "Instruments".into(), programs, address: Some(game.loops) };
    loaded.banks.insert(BankId(0), bank);
    loaded
}

impl Loaded {
    /// Adds an instrument and its sample, which starts and loops at these `places`.
    fn add(&mut self, rom: Reader, game: &Game, number: u16, memory: &Memory, [start, turn]: [u16; 2]) {
        let Some(decoded) = brr::decode(memory, start, turn) else { return };
        let (sample, id) = (SampleId(number.into()), InstrumentId(number.into()));
        self.samples.insert(
            sample,
            Sample {
                name: format!("Sample {number:03}"),
                rate: game.tuning(rom, number).ratio() * CHIP_RATE,
                root_key: ROOT_KEY,
                loop_start: decoded.loop_start,
                address: memory.origin(start),
                pcm: decoded.pcm,
            },
        );
        let source = Source::Sample { sample, fixed_rate: false, reverse: false };
        let envelope = game.envelope(rom, number);
        let address = self.samples[&sample].address;
        let origin = address.map(|address| InstrumentOrigin { address, bytes: envelope.to_vec() });
        let name = format!("Sampled {number:03}");
        self.instruments.insert(id, Instrument { name, zones: vec![zone(source, envelope)], origin });
    }
}

fn zone(source: Source, [adsr1, adsr2]: [u8; 2]) -> Zone {
    Zone {
        key_low: 0,
        key_high: 127,
        velocity_low: 0,
        velocity_high: 127,
        fixed_key: None,
        root_key: None,
        rate: None,
        pan: None,
        source,
        envelope: Envelope::Snes { adsr1, adsr2, gain: 0 },
        hardware_length: 0,
    }
}
