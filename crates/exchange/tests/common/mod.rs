#![allow(dead_code)]

use std::io::Cursor;
use std::sync::Arc;

use cartwright_core::*;
use cartwright_engine::{Mode, Sequence, SoundBank, Synth};
use rustysynth::{MidiFile, MidiFileSequencer, SoundFont, Synthesizer, SynthesizerSettings};

pub type Audio = Vec<[f32; 2]>;
pub const RATE: u32 = 44_100;

/// Plays our files with an unrelated player.
pub fn play_elsewhere(font: &[u8], midi: &[u8], seconds: f64) -> Audio {
    let font = Arc::new(SoundFont::new(&mut Cursor::new(font)).expect("SF2 rejected"));
    let midi = Arc::new(MidiFile::new(&mut Cursor::new(midi)).expect("MIDI rejected"));
    let mut settings = SynthesizerSettings::new(RATE as i32);
    settings.enable_reverb_and_chorus = false;
    settings.maximum_polyphony = 128;
    let mut player = MidiFileSequencer::new(Synthesizer::new(&font, &settings).unwrap());
    player.play(&midi, false);
    let count = (seconds * f64::from(RATE)) as usize;
    let (mut left, mut right) = (vec![0.0; count], vec![0.0; count]);
    player.render(&mut left, &mut right);
    left.into_iter().zip(right).map(|(l, r)| [l, r]).collect()
}

pub fn play_here(project: &Project, song: &Song, seconds: f64) -> Audio {
    let bank = Arc::new(SoundBank::new(project));
    let sequence = Arc::new(Sequence::new(project, song, &bank));
    let mut out = vec![[0.0; 2]; (seconds * f64::from(RATE)) as usize];
    Synth::new(&project.driver, bank, sequence, RATE, Mode::Clean).render(&mut out);
    out
}

pub fn loudness(audio: &[[f32; 2]]) -> f64 {
    let power: f64 = audio.iter().flatten().map(|s| f64::from(*s).powi(2)).sum();
    (power / (audio.len() * 2).max(1) as f64).sqrt()
}

/// Strength of a frequency in the mono mix.
pub fn strength(audio: &[[f32; 2]], hertz: f64) -> f64 {
    // Goertzel's method: a resonator at one frequency.
    let turn = hertz / f64::from(RATE) * std::f64::consts::TAU;
    let (mut last, mut before) = (0.0, 0.0);
    for (i, [l, r]) in audio.iter().enumerate() {
        let window = 0.5 - 0.5 * (i as f64 / audio.len() as f64 * std::f64::consts::TAU).cos();
        (last, before) = (f64::from(l + r) * window + 2.0 * turn.cos() * last - before, last);
    }
    (last * last + before * before - 2.0 * turn.cos() * last * before).max(0.0).sqrt() / audio.len() as f64
}

/// How strongly each semitone from C2 to B7 sounds, eighth of a second by eighth.
/// Blocks this short don't mind differences of a few cents.
pub fn semitones(audio: &[[f32; 2]]) -> Vec<f64> {
    let hertz = |key: i32| 440.0 * ((f64::from(key) - 69.0) / 12.0).exp2();
    audio
        .as_chunks::<5512>()
        .0
        .iter()
        .flat_map(|block| (36..108).map(move |key| strength(block, hertz(key))))
        .collect()
}

/// 1.0 if two spectra or envelopes have the same shape.
pub fn likeness(a: &[f64], b: &[f64]) -> f64 {
    let dot = |a: &[f64], b: &[f64]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f64>();
    dot(a, b) / (dot(a, a) * dot(b, b)).sqrt().max(1e-12)
}

/// A track's notes as heard: with instruments worked out, silent ones left out, and
/// same-key overlaps cut short as MIDI requires.
pub fn heard(track: &Track) -> Vec<(u32, u32, u8, u8, InstrumentId)> {
    let notes: Vec<(&Note, InstrumentId)> =
        track.notes.iter().filter_map(|note| Some((note, track.instrument_of(note)?))).collect();
    let mut out = Vec::new();
    for (i, (note, instrument)) in notes.iter().enumerate() {
        let next = notes[i + 1..].iter().find(|(n, _)| n.key == note.key).map_or(u32::MAX, |(n, _)| n.start);
        let length = note.length.max(1).min(next - note.start);
        if length > 0 {
            out.push((note.start, length, note.key, note.velocity, *instrument));
        }
    }
    out.sort();
    out
}
