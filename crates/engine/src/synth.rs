//! What every console's synth has in common.

use std::sync::Arc;

use cartwright_core::DriverProfile;

use crate::sequence::{Event, Sequence};
use crate::sequencer::{MAX_TRACKS, Sequencer};
use crate::{Mode, SoundBank, mp2k, nitro, snes};

/// Well below anything audible.
const FILTER_HERTZ: f64 = 5.0;
/// Most seconds of music to work through when starting in the middle of a note.
const LONGEST_RUN_UP: f64 = 8.0;
const FASTEST_ASSUMED: f64 = 150.0;

/// One console's sound driver and hardware.
pub(crate) trait Console: Send {
    fn sequencer(&self) -> &Sequencer;
    /// Plays one tick, or only applies its settings if `silent`.
    fn advance_tick(&mut self, silent: bool);
    /// Starts a note that lasts `length` ticks, or until `note_off` if 0.
    fn start_note(&mut self, track: usize, instrument: Option<u32>, key: u8, velocity: u8, length: u32);
    fn note_off(&mut self, key: u8);
    fn replace_sequence(&mut self, sequence: Arc<Sequence>) -> Arc<Sequence>;
    /// One bit per track. Muted tracks still take up voices, as they would in the game.
    fn set_muted(&mut self, tracks: u32);
    /// Calls back with the track and loudness, 0.0 to 1.0, of each voice.
    fn levels(&self, report: &mut dyn FnMut(usize, f32));
    fn active_voices(&self) -> usize;
    /// Whether there is still an echo to hear.
    fn ringing(&self) -> bool {
        false
    }
    /// Never allocates or locks.
    fn render(&mut self, out: &mut [[f32; 2]]);
}

/// Plays one song, or notes by hand, the way its console would.
pub struct Synth {
    console: Box<dyn Console>,
    output_rate: f64,
    /// Last input and output of the filter that removes any constant offset, as
    /// the console's output capacitors do.
    filter: [[f32; 2]; 2],
    filter_keep: f32,
}

impl Synth {
    pub fn new(
        profile: &DriverProfile,
        bank: Arc<SoundBank>,
        sequence: Arc<Sequence>,
        output_rate: u32,
        mode: Mode,
    ) -> Self {
        let output_rate = f64::from(output_rate.max(8000));
        let console: Box<dyn Console> = match profile.id.as_str() {
            "nitro" => Box::new(nitro::Nitro::new(profile, bank, sequence, output_rate, mode)),
            "nspc" => Box::new(snes::Snes::<snes::Nspc>::new(profile, bank, sequence, output_rate, mode)),
            "square" => Box::new(snes::Snes::<snes::Square>::new(profile, bank, sequence, output_rate, mode)),
            "rare" => Box::new(snes::Snes::<snes::Rare>::new(profile, bank, sequence, output_rate, mode)),
            _ => Box::new(mp2k::Mp2k::new(profile, bank, sequence, output_rate, mode)),
        };
        Self {
            console,
            output_rate,
            filter: [[0.0; 2]; 2],
            filter_keep: (-std::f64::consts::TAU * FILTER_HERTZ / output_rate).exp() as f32,
        }
    }

    /// Ticks played so far, counting loops.
    pub fn tick(&self) -> u64 {
        self.console.sequencer().tick
    }

    /// True once every track has ended and every voice and echo has faded.
    pub fn finished(&self) -> bool {
        !self.console.sequencer().any_active() && self.console.active_voices() == 0 && !self.console.ringing()
    }

    /// Voices sounding now, for meters and tests.
    pub fn active_voices(&self) -> usize {
        self.console.active_voices()
    }

    pub fn set_muted(&mut self, tracks: u32) {
        self.console.set_muted(tracks);
    }

    /// Jumps ahead. Notes that would be sounding by then are, just as if the song had
    /// played up to here. Takes time in proportion to the distance, so not for the
    /// audio thread.
    pub fn skip_to(&mut self, tick: u64) {
        let sequence = self.console.sequencer().sequence.clone();
        let mut sounding: Vec<(u64, usize, Event)> = Vec::new();
        for (index, track) in sequence.tracks.iter().enumerate().take(MAX_TRACKS) {
            sounding.extend(track.sounding_at(tick).map(|(start, note)| (start, index, note)));
        }
        sounding.sort_by_key(|(start, index, _)| (*start, *index));
        let Some(first) = sounding.first().map(|(start, ..)| *start) else {
            self.skip_silently(tick);
            return;
        };

        // Play from where the first of them starts, unheard, so that envelopes and
        // samples are where they should be. Notes from too long ago start late.
        let bpm = sequence.tempo.iter().map(|t| t.1).fold(FASTEST_ASSUMED, f64::max);
        let ticks_per_second = bpm / 60.0 * f64::from(sequence.ticks_per_quarter);
        let from = first.max(tick.saturating_sub((LONGEST_RUN_UP * ticks_per_second) as u64));
        self.skip_silently(from);
        for (start, index, note) in sounding {
            let Event::Note { length, key, velocity, instrument } = note else { continue };
            if start < from {
                // Counted down once before this tick is over.
                let left = (start + u64::from(length) - from) as u32 + 1;
                self.console.start_note(index, instrument, key, velocity, left);
            }
        }
        let limit = (LONGEST_RUN_UP * 4.0 * self.output_rate) as usize;
        let mut unheard = [[0.0; 2]];
        for _ in 0..limit {
            if self.tick() >= tick {
                return;
            }
            self.render(&mut unheard);
        }
        self.skip_silently(tick);
    }

    /// Applies every setting on the way but starts no notes.
    fn skip_silently(&mut self, tick: u64) {
        while self.tick() < tick && self.console.sequencer().any_active() {
            self.console.advance_tick(true);
        }
    }

    /// Whether [`Self::replace_sequence`] can take over in place: every track must
    /// still have the same length and loop.
    pub fn same_shape(old: &Sequence, new: &Sequence) -> bool {
        old.tracks.len() == new.tracks.len()
            && old.tracks.iter().zip(&new.tracks).all(|(a, b)| (a.loop_range, a.end) == (b.loop_range, b.end))
    }

    /// Swaps in an edited version of the same song without interrupting it. Notes
    /// already sounding finish as they were. Safe on the audio thread; the caller
    /// gets the old version back to free elsewhere.
    pub fn replace_sequence(&mut self, sequence: Arc<Sequence>) -> Arc<Sequence> {
        self.console.replace_sequence(sequence)
    }

    /// Plays a note by hand on the first track until [`Self::note_off`].
    pub fn note_on(&mut self, instrument: u32, key: u8, velocity: u8) {
        self.console.start_note(0, Some(instrument), key, velocity, 0);
    }

    pub fn note_off(&mut self, key: u8) {
        self.console.note_off(key);
    }

    /// Loudest voice of each track right now, 0.0 to 1.0.
    pub fn levels(&self, out: &mut [f32]) {
        out.fill(0.0);
        self.console.levels(&mut |track, loudness| {
            if let Some(level) = out.get_mut(track) {
                *level = level.max(loudness);
            }
        });
    }

    /// Fills `out` with stereo samples. Never allocates or locks.
    pub fn render(&mut self, out: &mut [[f32; 2]]) {
        self.console.render(out);
        let [input, output] = &mut self.filter;
        for sample in out {
            for side in 0..2 {
                output[side] = sample[side] - input[side] + self.filter_keep * output[side];
                input[side] = sample[side];
            }
            *sample = output.map(|s| s.clamp(-1.0, 1.0));
        }
    }
}
