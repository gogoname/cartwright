//! Plays songs of a made-up SNES game.

use std::sync::Arc;

use cartwright_core::*;
use cartwright_engine::{Mode, Sequence, SoundBank, Synth};
use cartwright_formats::testrom::{SnesCard, SquareCard};
use cartwright_formats::{RomImage, detect};

const RATE: u32 = 48_000;
const SILENCE: f32 = 1e-5;
const MODES: [Mode; 2] = [Mode::Faithful, Mode::Clean];

/// Instrument 0 is a looped square wave of 16 samples, 1 is noise and 2 a click.
fn project(voices: &[&[u8]]) -> Project {
    let card = SnesCard {
        early: false,
        sets: vec![vec![vec![voices.iter().map(|v| v.to_vec()).collect()]]],
        repeats: false,
        instruments: [[0, 0x8F, 0xE0, 0, 4, 0], [0x9C, 0xFF, 0xE0, 0, 1, 0], [1, 0xFF, 0xF2, 0x7F, 2, 0x80]]
            .concat(),
        drums: vec![],
        packed: false,
    };
    let rom = RomImage::from_bytes(card.finish()).unwrap();
    let (driver, candidate) = detect(&rom).unwrap();
    driver.extract(&rom, &candidate, &mut |_| {}).unwrap()
}

fn play(voices: &[&[u8]], mode: Mode, seconds: f64) -> Vec<[f32; 2]> {
    let project = project(voices);
    let bank = Arc::new(SoundBank::new(&project));
    let sequence = Arc::new(Sequence::new(&project, &project.songs[&SongId(1)], &bank));
    let mut out = vec![[0.0; 2]; (seconds * f64::from(RATE)) as usize];
    Synth::new(&project.driver, bank, sequence, RATE, mode).render(&mut out);
    out
}

fn rms(audio: &[[f32; 2]], side: usize) -> f32 {
    (audio.iter().map(|s| s[side] * s[side]).sum::<f32>() / audio.len() as f32).sqrt()
}

/// Strength of one frequency in the left, 1.0 being a full-scale sine.
fn strength(audio: &[[f32; 2]], hertz: f64) -> f64 {
    let (mut re, mut im) = (0.0, 0.0);
    for (i, sample) in audio.iter().enumerate() {
        let angle = i as f64 * hertz / f64::from(RATE) * std::f64::consts::TAU;
        re += f64::from(sample[0]) * angle.cos();
        im += f64::from(sample[0]) * angle.sin();
    }
    re.hypot(im) * 2.0 / audio.len() as f64
}

/// Sets the tempo so that 48 ticks take half a second.
const TEMPO: [u8; 2] = [0xE7, 49];

#[test]
fn samples_play_in_tune() {
    let middle_c = 32_000.0 * 535.0 * 4.0 / 4096.0 / 16.0;
    for mode in MODES {
        for (key, semitones) in [(0xA4, 0.0), (0x98, -12.0), (0xAB, 7.0)] {
            let audio = play(&[&[TEMPO[0], TEMPO[1], 96, 0x7F, key, 0]], mode, 0.5);
            let hertz = middle_c * f64::exp2(semitones / 12.0);
            let at = |cents: f64| strength(&audio, hertz * f64::exp2(cents / 1200.0));
            assert!(at(0.0) > 0.01, "{mode:?} {key:x}: {}", at(0.0));
            assert!(at(0.0) > at(40.0) && at(0.0) > at(-40.0), "{mode:?} {key:x}");
        }
    }
}

#[test]
fn notes_end_and_clicks_stop_by_themselves() {
    for mode in MODES {
        let audio = play(&[&[TEMPO[0], TEMPO[1], 48, 0x7F, 0xA4, 0xC9, 0]], mode, 1.0);
        assert!(rms(&audio[..20_000], 0) > 0.01);
        assert!(rms(&audio[30_000..], 0) < SILENCE);
        let audio = play(&[&[0xE0, 2, 96, 0x7F, 0xA4, 0]], mode, 0.5);
        let (click, after) = (rms(&audio[..1_000], 0), rms(&audio[1_000..], 0));
        assert!(click > SILENCE && after < SILENCE, "{mode:?}: {click} {after}");
    }
}

#[test]
fn pan_and_volume() {
    for mode in MODES {
        let side = |pan: u8, volume: u8| {
            let audio = play(&[&[0xE1, pan, 0xED, volume, 96, 0x7F, 0xA4, 0]], mode, 0.3);
            [rms(&audio, 0), rms(&audio, 1)]
        };
        let (right, middle, left) = (side(0, 200), side(10, 200), side(20, 200));
        assert!(right[0] < right[1] / 50.0 && left[1] < left[0] / 50.0);
        assert!((middle[0] - middle[1]).abs() < 0.001);
        // Volume is squared at the end.
        let ratio = middle[0] / side(10, 100)[0];
        assert!((3.5..4.8).contains(&ratio), "{ratio}");
    }
}

#[test]
fn noise_has_no_pitch() {
    for mode in MODES {
        let audio = play(&[&[0xE0, 1, 96, 0x7F, 0xA4, 0]], mode, 0.5);
        assert!(rms(&audio, 0) > 0.005);
        let strongest = (1..40).map(|i| strength(&audio, f64::from(i) * 250.0)).fold(0.0, f64::max);
        assert!(strongest < f64::from(rms(&audio, 0)) * 0.5, "{strongest}");
    }
}

#[test]
fn echoes_follow_a_note() {
    for mode in MODES {
        // A delay of 4 is 64 ms; each repeat is at half the volume.
        let echo: &[u8] =
            &[TEMPO[0], TEMPO[1], 0xF5, 1, 100, 100, 0xF7, 4, 64, 0, 6, 0x7F, 0xA4, 90, 0xC9, 0];
        let audio = play(&[echo], mode, 1.0);
        let dry = play(&[&[TEMPO[0], TEMPO[1], 6, 0x7F, 0xA4, 90, 0xC9, 0]], mode, 1.0);
        assert!(rms(&dry[8_000..], 0) < SILENCE);
        let repeat = |i: usize| rms(&audio[i * 3072..][..3072], 0);
        assert!(repeat(2) > 0.001, "{mode:?}");
        assert!(repeat(2) > repeat(4) && repeat(4) > repeat(6));
    }
}

#[test]
fn squares_driver_plays_in_tune_and_joins_notes() {
    // Two seconds of A, joined to the one an octave up, at 240 beats a minute.
    let voice = [0xF0, 240, 0xC4, 127, 0xC6, 0, 0xDC, 0x20, 0xD6, 5, 0xE4, 9 * 14, 0xD7, 9 * 14, 0xEB];
    let card = SquareCard { songs: vec![vec![voice.to_vec()]], base: 0 };
    let rom = RomImage::from_bytes(card.finish()).unwrap();
    let (driver, candidate) = detect(&rom).unwrap();
    let project = driver.extract(&rom, &candidate, &mut |_| {}).unwrap();
    let bank = Arc::new(SoundBank::new(&project));
    let sequence = Arc::new(Sequence::new(&project, &project.songs[&SongId(0)], &bank));
    for mode in MODES {
        let mut audio = vec![[0.0; 2]; 2 * RATE as usize];
        Synth::new(&project.driver, bank.clone(), sequence.clone(), RATE, mode).render(&mut audio);
        let second = RATE as usize;
        let (low, high) = (&audio[second / 10..second * 9 / 10], &audio[second * 11 / 10..second * 18 / 10]);
        assert!(strength(low, 2000.0) > 0.05 && strength(high, 2000.0) < 0.01, "{mode:?}");
        assert!(strength(high, 4000.0) > 0.05, "{mode:?}");
        assert!(rms(low, 1) < SILENCE);
        // Nothing starts over where they meet.
        let joint = &audio[second - second / 50..second + second / 50];
        assert!(joint.chunks(100).all(|part| rms(part, 0) > 0.03), "{mode:?}");
    }
}
