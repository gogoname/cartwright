//! SoundFont 2 files, for using a game's instruments in other software.

use std::collections::{BTreeSet, HashMap};
use std::f64::consts::TAU;

use anyhow::{Result, bail};
use cartwright_core::{DriverProfile, Envelope, InstrumentId, Project, SampleId, Source, Zone};
use cartwright_engine::Behaviour;
use cartwright_engine::nitro::shape;
use cartwright_engine::psg::{DUTY, chip_level, clock_noise, length_seconds, noise_rate};

use crate::{Style, Volumes, preset};

// Generator numbers from the SoundFont 2.01 specification.
const INITIAL_ATTENUATION: u16 = 48;
const PAN: u16 = 17;
const LFO_FREQUENCY: u16 = 24;
const ATTACK: u16 = 34;
const HOLD: u16 = 35;
const DECAY: u16 = 36;
const SUSTAIN: u16 = 37;
const RELEASE: u16 = 38;
const INSTRUMENT: u16 = 41;
const KEY_RANGE: u16 = 43;
const VELOCITY_RANGE: u16 = 44;
const COARSE_TUNE: u16 = 51;
const FINE_TUNE: u16 = 52;
const SAMPLE_ID: u16 = 53;
const SAMPLE_MODES: u16 = 54;
const SCALE_TUNING: u16 = 56;
const ROOT_KEY: u16 = 58;
const VIBRATO_TO_PITCH: u16 = 6;

/// Players are only required to handle rates in this range.
const RATES: std::ops::RangeInclusive<f64> = 400.0..=50_000.0;
/// Shortest loop the format allows, and the copies of it needed on either side.
const SHORTEST_LOOP: usize = 32;
const LOOP_MARGIN: usize = 8;
/// Silence required after every sample.
const GAP: usize = 46;
/// Envelopes in this format fall by this many decibels over their stated time.
const FULL_FALL: f64 = 100.0;
/// Highest frequency put into chip sounds.
const BRIGHTEST: f64 = 18_000.0;
/// Of 15. Tracks rarely play chip channels near their loudest.
const TYPICAL_CHIP_VOLUME: u32 = 6;
/// Chip envelopes move at this many steps a second.
const CHIP_CLOCK: f64 = 64.0;

/// Noise is stored with each value held for this many samples.
const HISS_HOLD: usize = 8;

/// A stored sample and how to play it.
#[derive(Clone, Copy)]
struct Stored {
    index: u16,
    /// Rate it should play at, at its root key.
    rate: f64,
    looped: bool,
}

struct SampleHeader {
    name: String,
    start: u32,
    end: u32,
    loop_start: u32,
    loop_end: u32,
    rate: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    Pcm {
        sample: SampleId,
        reverse: bool,
    },
    /// A cycle's shape as steps, and which octave it's for.
    Cycle {
        steps: [u8; 32],
        octave: u8,
    },
    Noise {
        short: bool,
        held: bool,
    },
    Hiss,
}

struct Builder<'a> {
    project: &'a Project,
    pcm: Vec<i16>,
    headers: Vec<SampleHeader>,
    stored: HashMap<Key, Stored>,
}

type Generators = Vec<(u16, u16)>;

fn range(low: u8, high: u8) -> u16 {
    u16::from_le_bytes([low, high])
}

fn signed(value: f64) -> u16 {
    value.round().clamp(-32768.0, 32767.0) as i16 as u16
}

/// Seconds as the format's logarithmic time units.
fn time(seconds: f64) -> u16 {
    if seconds <= 0.001 {
        signed(-12000.0)
    } else {
        signed((seconds.log2() * 1200.0).clamp(-12000.0, 8000.0))
    }
}

fn centibels(level: f64) -> u16 {
    if level <= 1e-5 { 1000 } else { signed((-200.0 * level.log10()).clamp(0.0, 1000.0)) }
}

/// Writes the given instruments. Each keeps the bank and program that exported MIDI
/// files use for it, whichever others are included.
pub fn export(project: &Project, instruments: &BTreeSet<InstrumentId>) -> Result<Vec<u8>> {
    let mut builder = Builder { project, pcm: Vec::new(), headers: Vec::new(), stored: HashMap::new() };
    let mut presets = Vec::new();
    let mut written: Vec<(String, Vec<Generators>)> = Vec::new();
    let mut known: Vec<(&[Zone], u16)> = Vec::new();
    for id in instruments {
        let (Some(instrument), Some((bank, program))) = (project.instruments.get(id), preset(*id)) else {
            continue;
        };
        let same = known.iter().find(|(zones, _)| *zones == instrument.zones.as_slice());
        let index = match same {
            Some((_, index)) => *index,
            None => {
                let zones: Vec<Generators> = instrument.zones.iter().flat_map(|z| builder.zone(z)).collect();
                if zones.is_empty() {
                    continue;
                }
                let index = written.len() as u16;
                known.push((&instrument.zones, index));
                written.push((instrument.name.clone(), zones));
                index
            }
        };
        presets.push((bank, program, instrument.name.clone(), index));
    }
    if presets.is_empty() {
        bail!("there are no instruments to export");
    }
    builder.write(presets, written)
}

impl Builder<'_> {
    /// One zone of ours may need several, as chip sounds are stored per octave.
    fn zone(&mut self, zone: &Zone) -> Vec<Generators> {
        let driver = &self.project.driver;
        let volumes = Volumes::new(Style::Standard, driver);
        let velocity = |v: u8| volumes.to_midi(v.into());
        let mut common: Generators = Vec::new();
        if let Some(pan) = zone.pan {
            common.push((PAN, signed(f64::from(pan) / 64.0 * 500.0)));
        }
        let speed = driver.param(cartwright_core::Param::LfoSpeed).map_or(22, |s| s.default);
        let hertz = f64::from(speed) * Behaviour::of(driver).vibrato_hertz;
        common.push((LFO_FREQUENCY, signed(1200.0 * (hertz.max(0.1) / 8.176).log2())));
        let wave = matches!(zone.source, Source::Wave { .. });
        envelope(&mut common, zone, driver, wave);

        // Keys split into parts that each play one stored sample.
        let mut parts: Vec<(u8, u8, Generators, Stored)> = Vec::new();
        let (low, high) = (zone.key_low, zone.key_high.min(127));
        match &zone.source {
            Source::Sample { sample, fixed_rate, reverse } => {
                if matches!(zone.envelope, Envelope::Nitro { .. }) {
                    // Chip sounds are as loud as samples here, but are stored at half
                    // level to leave room.
                    common.push((INITIAL_ATTENUATION, 60));
                }
                let Some(stored) = self.pcm(*sample, *reverse) else { return Vec::new() };
                let root = zone.root_key.unwrap_or(self.project.samples[sample].root_key);
                let extra = if *fixed_rate {
                    let rate = f64::from(driver.mix_rate);
                    pinned(1200.0 * (rate / stored.rate).log2())
                } else if let Some(key) = zone.fixed_key {
                    pinned((f64::from(key) - f64::from(root)) * 100.0)
                } else {
                    vec![(ROOT_KEY, root.min(127).into())]
                };
                // The same sample may be tuned differently in each instrument.
                let mut extra = extra;
                if let Some(rate) = zone.rate.filter(|_| !*fixed_rate) {
                    let cents = 1200.0 * (rate / self.project.samples[sample].rate).log2();
                    extra.push((FINE_TUNE, signed(cents)));
                }
                parts.push((low, high, extra, stored));
            }
            Source::Pulse { eighths } => {
                let start = 32 - usize::from((*eighths).min(7)) * 4;
                let steps = std::array::from_fn(|i| if i >= start { 15 } else { 0 });
                for root in (0..128u8).step_by(12) {
                    let (first, last) = (low.max(root), high.min(root + 11));
                    if first <= last {
                        let hertz = |key: u8| shape::chip_rate(key.into()) / 8.0;
                        // Numbered apart from the other chips' octaves.
                        let stored = self.cycle(steps, 100 + root / 12, hertz(root), hertz(root + 11));
                        parts.push((first, last, vec![(ROOT_KEY, root.into())], stored));
                    }
                }
            }
            Source::Hiss { speed } => {
                let stored = self.hiss();
                let rate = cartwright_engine::snes::shape::noise_rate(*speed);
                // Each value is stored several times over.
                let cents = 1200.0 * (rate * HISS_HOLD as f64 / stored.rate).log2();
                parts.push((low, high, pinned(cents), stored));
            }
            Source::Noise { .. } if matches!(zone.envelope, Envelope::Nitro { .. }) => {
                let stored = self.hiss();
                parts.push((low, high, vec![(ROOT_KEY, 60)], stored));
            }
            Source::Square { duty, .. } => {
                let bits = DUTY[usize::from(duty & 3)];
                let steps = std::array::from_fn(|i| if bits >> (i / 4) & 1 != 0 { 15 } else { 0 });
                self.chip(&mut parts, zone, steps, 1.0);
            }
            Source::Wave { steps: packed } => {
                let steps =
                    std::array::from_fn(|i| if i % 2 == 0 { packed[i / 2] >> 4 } else { packed[i / 2] & 15 });
                self.chip(&mut parts, zone, steps, 0.5);
            }
            Source::Noise { short } => match zone.fixed_key {
                Some(key) => {
                    let (extra, stored) = self.noise(key, *short);
                    parts.push((low, high, extra, stored));
                }
                // Four pitches an octave, so no single tuning covers the keys.
                None => {
                    for key in low.max(21)..=high.min(80) {
                        let (extra, stored) = self.noise(key, *short);
                        let first = if key == 21 { low.min(21) } else { key };
                        let last = if key == 80 { high.max(80) } else { key };
                        parts.push((first.max(low), last.min(high), extra, stored));
                    }
                }
            },
        }
        parts
            .into_iter()
            .map(|(low, high, extra, stored)| {
                let mut all = vec![(KEY_RANGE, range(low, high))];
                if (zone.velocity_low, zone.velocity_high) != (0, 127) {
                    let limits = range(velocity(zone.velocity_low), velocity(zone.velocity_high));
                    all.push((VELOCITY_RANGE, limits));
                }
                all.extend(&common);
                // Stored rates are whole numbers within limits; tuning makes up the rest.
                let written = f64::from(self.headers[usize::from(stored.index)].rate);
                let mut cents = 1200.0 * (stored.rate / written).log2();
                for (generator, value) in extra {
                    if generator == FINE_TUNE {
                        cents += f64::from(value as i16);
                    } else if generator == COARSE_TUNE {
                        cents += f64::from(value as i16) * 100.0;
                    } else {
                        all.push((generator, value));
                    }
                }
                let coarse = (cents / 100.0).round().clamp(-120.0, 120.0);
                let fine = (cents - coarse * 100.0).round().clamp(-99.0, 99.0);
                all.extend([(COARSE_TUNE, coarse), (FINE_TUNE, fine)].map(|(g, v)| (g, signed(v))));
                all.push((SAMPLE_MODES, u16::from(stored.looped)));
                all.push((SAMPLE_ID, stored.index));
                all
            })
            .collect()
    }

    fn pcm(&mut self, id: SampleId, reverse: bool) -> Option<Stored> {
        let key = Key::Pcm { sample: id, reverse };
        if let Some(stored) = self.stored.get(&key) {
            return Some(*stored);
        }
        let sample = self.project.samples.get(&id).filter(|s| !s.pcm.is_empty())?;
        let mut data = sample.pcm.to_vec();
        if reverse {
            data.reverse();
        }
        let start = sample.loop_start.map(|s| s as usize).filter(|s| *s < data.len());
        Some(self.store(key, &sample.name, data, start, sample.rate))
    }

    /// Square and wave channels, one stored cycle for each octave so that high notes
    /// don't alias. `octave` is 0.5 if the sound is an octave below its key.
    fn chip(
        &mut self,
        parts: &mut Vec<(u8, u8, Generators, Stored)>,
        zone: &Zone,
        steps: [u8; 32],
        ratio: f64,
    ) {
        let hertz = |key: u8| 440.0 * ((f64::from(key) - 69.0) / 12.0).exp2() * ratio;
        let (low, high) = (zone.key_low, zone.key_high.min(127));
        if let Some(key) = zone.fixed_key {
            let key = key.max(36);
            let octave = (key - 36) / 12;
            let root = 36 + octave * 12;
            let stored = self.cycle(steps, octave, hertz(root), hertz(root + 11));
            parts.push((low, high, pinned(f64::from(key - root) * 100.0), stored));
            return;
        }
        if low < 36 {
            // The chip can't go lower, so these keys all sound the same.
            let stored = self.cycle(steps, 0, hertz(36), hertz(47));
            parts.push((low, high.min(35), pinned(0.0), stored));
        }
        for octave in 0..8 {
            let root = 36 + octave * 12;
            let (first, last) = (low.max(root), high.min(root + 11));
            if first <= last {
                let stored = self.cycle(steps, octave, hertz(root), hertz(root + 11));
                parts.push((first, last, vec![(ROOT_KEY, root.into())], stored));
            }
        }
    }

    fn cycle(&mut self, steps: [u8; 32], octave: u8, lowest: f64, highest: f64) -> Stored {
        let key = Key::Cycle { steps, octave };
        if let Some(stored) = self.stored.get(&key) {
            return *stored;
        }
        let mut length = 512usize;
        while lowest * length as f64 > *RATES.end() && length > 8 {
            length /= 2;
        }
        let harmonics = ((BRIGHTEST / highest) as usize).clamp(1, length / 2 - 1);
        // Exact spectrum of the staircase, without its constant part.
        let mut wave = vec![0.0f64; length];
        for h in 1..=harmonics {
            let (mut re, mut im) = (0.0, 0.0);
            for (i, step) in steps.iter().enumerate() {
                let value = f64::from(*step) / 7.5 - 1.0;
                let (from, to) = (i as f64 / 32.0, (i + 1) as f64 / 32.0);
                let angle = |t: f64| TAU * h as f64 * t;
                re += value * (angle(to).sin() - angle(from).sin()) / (TAU * h as f64);
                im += value * (angle(from).cos() - angle(to).cos()) / (TAU * h as f64);
            }
            for (i, out) in wave.iter_mut().enumerate() {
                let angle = TAU * h as f64 * i as f64 / length as f64;
                *out += 2.0 * (re * angle.cos() + im * angle.sin());
            }
        }
        let level = self.chip_scale();
        let data = wave.iter().map(|v| (v * level).round().clamp(-32768.0, 32767.0) as i16).collect();
        self.store(key, "Chip wave", data, Some(0), lowest * length as f64)
    }

    /// Room is left for the overshoot of band-limited waves.
    fn chip_scale(&self) -> f64 {
        let master = f64::from(self.project.driver.master_volume) * 16.0;
        32767.0 * chip_level(master.max(1.0)).min(0.75)
    }

    /// Noise that follows the keyboard. Steps are held, to keep their edges sharp.
    fn hiss(&mut self) -> Stored {
        if let Some(stored) = self.stored.get(&Key::Hiss) {
            return *stored;
        }
        let level = self.chip_scale() as i16;
        let mut register = 0x7FFF;
        let mut data = Vec::with_capacity(32_767 * HISS_HOLD);
        for _ in 0..32_767 {
            data.extend(std::iter::repeat_n(if register & 1 == 0 { level } else { -level }, HISS_HOLD));
            register = clock_noise(register, false);
        }
        self.store(Key::Hiss, "Noise", data, Some(0), shape::chip_rate(60.0) * HISS_HOLD as f64)
    }

    fn noise(&mut self, key: u8, short: bool) -> (Generators, Stored) {
        let steps_per_second = noise_rate(key.into());
        // Slow noise is stored with each step held, to keep its edges sharp.
        let held = steps_per_second <= 12_000.0;
        let hold = if held { 4 } else { 1 };
        let id = Key::Noise { short, held };
        let stored = match self.stored.get(&id) {
            Some(stored) => *stored,
            None => {
                let level = self.chip_scale() as i16;
                let count = if short { 127 * 8 } else { 32_767 };
                let mut register = 0x7FFF;
                // The short pattern takes a moment to settle.
                (0..64).for_each(|_| register = clock_noise(register, short));
                let mut data = Vec::with_capacity(count * hold);
                for _ in 0..count {
                    data.extend(std::iter::repeat_n(if register & 1 == 0 { level } else { -level }, hold));
                    register = clock_noise(register, short);
                }
                self.store(id, if short { "Metallic noise" } else { "Noise" }, data, Some(0), 32_768.0)
            }
        };
        let wanted = steps_per_second * hold as f64;
        // Faster than can be heard, hiss only gets quieter. The metallic kind has a
        // pitch, so it keeps its true speed.
        let playable = if short { wanted } else { wanted.min(48_000.0) };
        let mut extra = pinned(1200.0 * (playable / stored.rate).log2());
        if wanted > playable {
            extra.push((INITIAL_ATTENUATION, signed(100.0 * (wanted / playable).log10())));
        }
        (extra, stored)
    }

    fn store(
        &mut self,
        key: Key,
        name: &str,
        data: Vec<i16>,
        loop_start: Option<usize>,
        rate: f64,
    ) -> Stored {
        let start = self.pcm.len();
        let (mut loop_from, mut loop_to) = (0, data.len());
        self.pcm.extend(&data);
        if let Some(from) = loop_start {
            let body = &data[from..];
            // Repeat short loops until they meet the format's minimum sizes.
            let skip = LOOP_MARGIN.saturating_sub(from).div_ceil(body.len()) * body.len();
            let length = SHORTEST_LOOP.div_ceil(body.len()) * body.len();
            loop_from = from + skip;
            loop_to = loop_from + length;
            let total = loop_to + LOOP_MARGIN;
            self.pcm.extend(body.iter().cycle().take(total - data.len()));
        }
        let end = self.pcm.len();
        self.pcm.resize(end + GAP, 0);
        let mut written = rate;
        while written > *RATES.end() {
            written /= 2.0;
        }
        while written < *RATES.start() {
            written *= 2.0;
        }
        let index = self.headers.len() as u16;
        self.headers.push(SampleHeader {
            name: name.into(),
            start: start as u32,
            end: end as u32,
            loop_start: (start + loop_from) as u32,
            loop_end: (start + loop_to) as u32,
            rate: written.round() as u32,
        });
        let stored = Stored { index, rate, looped: loop_start.is_some() };
        self.stored.insert(key, stored);
        stored
    }

    // ----- File structure -----

    fn write(
        self,
        presets: Vec<(u8, u8, String, u16)>,
        instruments: Vec<(String, Vec<Generators>)>,
    ) -> Result<Vec<u8>> {
        let word = |out: &mut Vec<u8>, value: usize| -> Result<()> {
            let Ok(value) = u16::try_from(value) else {
                bail!(
                    "there are too many instruments for one SF2 file ({value}). Export only the ones your songs use"
                );
            };
            out.extend(value.to_le_bytes());
            Ok(())
        };

        let (mut phdr, mut pbag, mut pgen) = (Vec::new(), Vec::new(), Vec::new());
        for (i, (bank, program, preset, instrument)) in presets.iter().enumerate() {
            name(&mut phdr, preset);
            for value in [usize::from(*program), usize::from(*bank), i] {
                word(&mut phdr, value)?;
            }
            phdr.extend([0; 12]);
            word(&mut pbag, i)?;
            word(&mut pbag, 0)?;
            word(&mut pgen, INSTRUMENT.into())?;
            word(&mut pgen, usize::from(*instrument))?;
        }
        name(&mut phdr, "EOP");
        for value in [0, 0, presets.len()] {
            word(&mut phdr, value)?;
        }
        phdr.extend([0; 12]);
        word(&mut pbag, presets.len())?;
        word(&mut pbag, 0)?;
        pgen.extend([0; 4]);

        let (mut inst, mut ibag, mut imod, mut igen) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let (mut bags, mut generators) = (0, 0);
        // Vibrato depth: a full mod wheel means more on this console than the
        // format's own default, which this replaces.
        let deepest = Behaviour::of(&self.project.driver).vibrato_cents;
        for (i, (title, zones)) in instruments.iter().enumerate() {
            name(&mut inst, title);
            word(&mut inst, bags)?;
            // A zone without a sample applies to the whole instrument.
            word(&mut ibag, generators)?;
            word(&mut ibag, i)?;
            bags += 1;
            for value in [0x0081, VIBRATO_TO_PITCH, signed(deepest), 0, 0] {
                imod.extend(value.to_le_bytes());
            }
            // What all its zones share is written once, or big drum kits would soon
            // exceed the format's limits.
            let local = [KEY_RANGE, VELOCITY_RANGE, SAMPLE_ID];
            let shared: Generators = zones[0]
                .iter()
                .filter(|setting| !local.contains(&setting.0) && zones.iter().all(|z| z.contains(setting)))
                .copied()
                .collect();
            for (generator, value) in &shared {
                igen.extend(generator.to_le_bytes());
                igen.extend(value.to_le_bytes());
            }
            generators += shared.len();
            for zone in zones {
                word(&mut ibag, generators)?;
                word(&mut ibag, i + 1)?;
                bags += 1;
                for (generator, value) in zone.iter().filter(|setting| !shared.contains(setting)) {
                    generators += 1;
                    igen.extend(generator.to_le_bytes());
                    igen.extend(value.to_le_bytes());
                }
            }
        }
        name(&mut inst, "EOI");
        word(&mut inst, bags)?;
        word(&mut ibag, generators)?;
        word(&mut ibag, instruments.len())?;
        imod.extend([0; 10]);
        igen.extend([0; 4]);

        let mut shdr = Vec::new();
        for sample in &self.headers {
            name(&mut shdr, &sample.name);
            for value in [sample.start, sample.end, sample.loop_start, sample.loop_end, sample.rate] {
                shdr.extend(value.to_le_bytes());
            }
            shdr.extend([60, 0]); // Root key; zones always state their own.
            shdr.extend([0u16, 1].map(u16::to_le_bytes).concat()); // Mono.
        }
        name(&mut shdr, "EOS");
        shdr.extend([0; 26]);

        let mut title: Vec<u8> = ascii(&self.project.name, 60).into();
        // Text ends with a zero and has an even length.
        title.resize(title.len() / 2 * 2 + 2, 0);
        let info = [
            chunk(b"ifil", &[2, 0, 1, 0]),
            chunk(b"isng", b"EMU8000\0"),
            chunk(b"INAM", &title),
            chunk(b"ISFT", b"Cartwright\0\0"),
        ];
        let pcm: Vec<u8> = self.pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
        let data = [
            chunk(b"phdr", &phdr),
            chunk(b"pbag", &pbag),
            chunk(b"pmod", &[0; 10]),
            chunk(b"pgen", &pgen),
            chunk(b"inst", &inst),
            chunk(b"ibag", &ibag),
            chunk(b"imod", &imod),
            chunk(b"igen", &igen),
            chunk(b"shdr", &shdr),
        ];
        let body = [
            b"sfbk".to_vec(),
            list(b"INFO", &info.concat()),
            list(b"sdta", &chunk(b"smpl", &pcm)),
            list(b"pdta", &data.concat()),
        ];
        Ok(chunk(b"RIFF", &body.concat()))
    }
}

/// Plays at one pitch whichever key is pressed, `cents` away from the root.
fn pinned(cents: f64) -> Generators {
    let coarse = (cents / 100.0).round();
    let fine = signed(cents - coarse * 100.0);
    vec![(ROOT_KEY, 60), (SCALE_TUNING, 0), (COARSE_TUNE, signed(coarse)), (FINE_TUNE, fine)]
}

fn envelope(out: &mut Generators, zone: &Zone, driver: &DriverProfile, wave: bool) {
    // Falling by a constant factor each frame is a straight line in decibels,
    // which is just what the format describes.
    let fall = |factor: u8| match factor {
        0 => 0.0,
        factor => FULL_FALL / (20.0 * (256.0 / f64::from(factor)).log10()) / driver.frame_rate,
    };
    match zone.envelope {
        Envelope::Mp2k { attack, decay, sustain, release } => {
            let frames = 255.0 / f64::from(attack).max(0.01);
            let rise = if attack == 255 { 0.0 } else { frames / driver.frame_rate };
            out.push((ATTACK, time(rise)));
            out.push((DECAY, time(fall(decay))));
            out.push((SUSTAIN, centibels(f64::from(sustain) / 255.0)));
            out.push((RELEASE, time(fall(release))));
        }
        Envelope::Nitro { attack, decay, sustain, release } => {
            let fall = |value: u8| FULL_FALL / shape::fall_rate(value, driver.frame_rate);
            // The rise is fast at first and then slow, so match where it's halfway.
            out.push((ATTACK, time(2.0 * shape::attack_seconds(attack, driver.frame_rate))));
            out.push((DECAY, time(if sustain == 127 { 0.0 } else { fall(decay) })));
            out.push((SUSTAIN, signed((shape::depth(sustain) * 10.0).min(1000.0))));
            out.push((RELEASE, time(if release == 255 { 100.0 } else { fall(release) })));
        }
        Envelope::Snes { adsr1, adsr2, gain } => {
            use cartwright_engine::snes::shape;
            let forever = 100.0;
            let fall = |speed: u8| shape::fall_seconds(speed).unwrap_or(forever);
            let (rise, fall, rest) = if adsr1 & 0x80 != 0 {
                let level = f64::from((adsr2 >> 5) + 1) / 8.0;
                let decay = fall((adsr1 >> 3 & 14) + 16);
                let fade = fall(adsr2 & 31);
                // A fade goes on after the decay, but here there's room for only one
                // of them. Keep the time it takes to fall by 30 dB, which is about
                // when it stops being heard.
                let first = (-20.0 * level.log10()).min(30.0);
                let both = (decay * first + fade * (30.0 - first)) / 30.0;
                let steady = adsr2 & 31 == 0;
                let fall = if steady { decay } else { both };
                (shape::attack_seconds(adsr1), fall, if steady { centibels(level) } else { 1000 })
            } else {
                match gain >> 5 {
                    0..=3 => (0.0, 0.0, centibels(f64::from(gain) / 128.0)),
                    4 | 5 => (0.0, fall(gain & 31), 1000),
                    _ => (64.0 / shape::noise_rate(gain & 31), 0.0, 0),
                }
            };
            out.extend([(ATTACK, time(rise)), (DECAY, time(fall)), (SUSTAIN, rest)]);
            out.push((RELEASE, time(0.008)));
        }
        Envelope::Psg { attack, decay, sustain, release } => {
            // Chip volumes move in even steps instead, so quiet notes reach silence
            // sooner. This is right for a typical note.
            let full = f64::from(TYPICAL_CHIP_VOLUME);
            // The driver rounds this up.
            let sustain = f64::from((TYPICAL_CHIP_VOLUME * u32::from(sustain.min(15)) + 15) >> 4);
            let steps = |pace: u8, count: f64| f64::from(pace) * count / CHIP_CLOCK;
            let to_silence = |pace: u8| steps(pace, full) * FULL_FALL / 30.0;
            let decay = if sustain == 0.0 {
                to_silence(decay)
            } else if sustain < full {
                steps(decay, full - sustain) * FULL_FALL / (20.0 * (full / sustain).log10())
            } else {
                0.0
            };
            let limit = length_seconds(zone.hardware_length, wave);
            out.push((ATTACK, time(steps(attack, full))));
            match limit {
                // The chip cuts the note off by itself.
                Some(seconds) => out.extend([(HOLD, time(seconds)), (DECAY, time(0.0)), (SUSTAIN, 1000)]),
                None => out.extend([(DECAY, time(decay)), (SUSTAIN, centibels(sustain / full))]),
            }
            out.push((RELEASE, time(to_silence(release))));
        }
    }
}

fn ascii(text: &str, limit: usize) -> String {
    text.chars().map(|c| if c.is_ascii() && !c.is_ascii_control() { c } else { '?' }).take(limit).collect()
}

/// Names are 20 bytes, ending with a zero.
fn name(out: &mut Vec<u8>, text: &str) {
    let text = ascii(text, 19);
    out.extend(text.bytes().chain(std::iter::repeat(0)).take(20));
}

fn chunk(id: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = id.to_vec();
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(data);
    out.resize(out.len().next_multiple_of(2), 0);
    out
}

fn list(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    chunk(b"LIST", &[kind.as_slice(), data].concat())
}
