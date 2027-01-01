//! The DS synth, on artificial songs.

use std::sync::Arc;

use cartwright_core::*;
use cartwright_engine::{Mode, Sequence, SoundBank, Synth};
use cartwright_formats::testrom::{TestCard, sound, wave16};
use cartwright_formats::{RomImage, detect};

const RATE: u32 = 48_000;
const TICK: f64 = 60.0 / 120.0 / 48.0;
const FIN: u8 = 0xFF;
const MODES: [Mode; 2] = [Mode::Faithful, Mode::Clean];

/// Programs: 0 a looped square wave of 8 samples, 1 a pulse, 2 noise, 3 a slow fade,
/// 4 a steady level that never ends.
fn project(song: &[u8]) -> Project {
    let steady = [127, 127, 127, 127];
    let card = TestCard {
        songs: vec![song.to_vec()],
        waves: vec![
            wave16(Some(0), &[16_000, 16_000, 16_000, 16_000, -16_000, -16_000, -16_000, -16_000]),
            wave16(None, &[16_000; 4000]),
        ],
        instruments: vec![
            (1, sound(0, 60, steady, 64)),
            (2, sound(3, 60, steady, 64)),
            (3, sound(0, 60, steady, 64)),
            (1, sound(0, 60, [127, 127, 127, 60], 64)),
            (1, sound(1, 60, [127, 127, 127, 255], 64)),
        ],
        names: vec![],
    };
    let rom = RomImage::from_bytes(card.finish()).unwrap();
    let (driver, candidate) = detect(&rom).unwrap();
    driver.extract(&rom, &candidate, &mut |_| {}).unwrap()
}

fn synth(project: &Project, mode: Mode) -> Synth {
    let bank = Arc::new(SoundBank::new(project));
    let sequence = Arc::new(Sequence::new(project, &project.songs[&SongId(0)], &bank));
    Synth::new(&project.driver, bank, sequence, RATE, mode)
}

fn play(song: &[u8], mode: Mode, seconds: f64) -> Vec<[f32; 2]> {
    let mut out = vec![[0.0; 2]; (seconds * f64::from(RATE)) as usize];
    synth(&project(song), mode).render(&mut out);
    out
}

fn part(audio: &[[f32; 2]], from: f64, to: f64) -> &[[f32; 2]] {
    &audio[(from * f64::from(RATE)) as usize..(to * f64::from(RATE)) as usize]
}

fn hertz(audio: &[[f32; 2]]) -> f64 {
    let rises = audio.windows(2).filter(|w| w[0][0] < 0.0 && w[1][0] >= 0.0).count();
    rises as f64 * f64::from(RATE) / audio.len() as f64
}

fn loudness(audio: &[[f32; 2]], side: usize) -> f64 {
    (audio.iter().map(|s| f64::from(s[side]).powi(2)).sum::<f64>() / audio.len() as f64).sqrt()
}

#[test]
fn pitches() {
    // The sample's cycle is 8 frames at 7999 Hz; a pulse at key 60 is middle C.
    for mode in MODES {
        for (program, key, expected) in [(0, 60, 999.8), (0, 48, 499.9), (1, 60, 261.6), (1, 69, 440.0)] {
            let audio = play(&[0x81, program, key, 127, 0x83, 0x00, FIN], mode, 1.0);
            let found = hertz(&audio);
            assert!((found / expected - 1.0).abs() < 0.012, "{mode:?} {program} {key}: {found}");
        }
    }
}

#[test]
fn bends_and_slides() {
    for mode in MODES {
        // Bent up by half the range of 24 semitones.
        let bent = play(&[0xC5, 24, 0xC4, 64, 60, 127, 0x83, 0x00, FIN], mode, 1.0);
        assert!((hertz(&bent) / 1999.6 - 1.0).abs() < 0.012, "{mode:?}");
        // A slide from an octave below lasts as long as the note, 384 ticks or 4 s.
        let slide = play(&[0xC9, 48, 60, 127, 0x83, 0x00, FIN], mode, 4.0);
        let (start, end) = (hertz(part(&slide, 0.0, 0.2)), hertz(part(&slide, 3.8, 4.0)));
        assert!((500.0..525.0).contains(&start) && (970.0..1003.0).contains(&end), "{start} {end}");
    }
}

#[test]
fn volumes_add_up_on_a_curve() {
    let full = |song: &[u8]| loudness(part(&play(song, Mode::Clean, 0.5), 0.1, 0.5), 0);
    let reference = full(&[60, 127, 96, FIN]);
    // Each setting at 64 is 11.9 dB quieter, wherever it's made.
    for setting in [&[0xC1, 64][..], &[0xD5, 64], &[0xC2, 64]] {
        let quieter = full(&[setting, &[60, 127, 96, FIN]].concat());
        let decibels = 20.0 * (quieter / reference).log10();
        assert!((decibels + 11.9).abs() < 0.1, "{setting:?}: {decibels}");
    }
    let velocity = 20.0 * (full(&[60, 64, 96, FIN]) / reference).log10();
    assert!((velocity + 11.9).abs() < 0.1, "{velocity}");
}

#[test]
fn pans_across() {
    for mode in MODES {
        let left = play(&[0xC0, 0, 60, 127, 96, FIN], mode, 0.5);
        assert!(loudness(&left, 0) > 0.2 && loudness(&left, 1) < 0.001);
        let right = play(&[0xC0, 127, 60, 127, 96, FIN], mode, 0.5);
        assert!(loudness(&right, 1) > 0.2 && loudness(&right, 0) < 0.001);
    }
}

#[test]
fn releases_fall_evenly_in_decibels() {
    // Release 60 falls 116/128 of a tenth of a decibel each step, 17.4 dB a second.
    let audio = play(&[0x81, 3, 60, 127, 24, 0x80, 0x87, 0x00, FIN], Mode::Clean, 2.0);
    let level = |at: f64| 20.0 * loudness(part(&audio, at, at + 0.1), 0).log10();
    let fall = level(0.5) - level(1.5);
    assert!((fall - 17.4).abs() < 0.3, "{fall}");
}

#[test]
fn release_255_lets_the_sample_finish() {
    for mode in MODES {
        let audio = play(&[0xC0, 0, 0x81, 4, 60, 127, 6, 0x80, 96, FIN], mode, 1.0);
        assert!(loudness(part(&audio, 0.3, 0.45), 0) > 0.0);
        assert_eq!(synth_voices(&[0x81, 4, 60, 127, 6, 0x80, 96, FIN], mode, 0.4), 1);
        assert_eq!(synth_voices(&[0x81, 4, 60, 127, 6, 0x80, 96, FIN], mode, 0.6), 0);
    }
}

fn synth_voices(song: &[u8], mode: Mode, seconds: f64) -> usize {
    let mut synth = synth(&project(song), mode);
    synth.render(&mut vec![[0.0; 2]; (seconds * f64::from(RATE)) as usize]);
    synth.active_voices()
}

#[test]
fn joined_notes_share_a_voice() {
    let separate = [0xC7, 0, 60, 127, 96, 64, 127, 96, 0x80, 96, FIN];
    assert_eq!(synth_voices(&separate, Mode::Faithful, 0.1), 2);
    let joined = [0xC7, 0, 0xC8, 1, 60, 127, 0, 0x80, 24, 72, 127, 0, 0x80, 96, FIN];
    assert_eq!(synth_voices(&joined, Mode::Faithful, 24.0 * TICK + 0.1), 1);
    let audio = play(&joined, Mode::Clean, 1.0);
    assert!((hertz(part(&audio, 0.4, 0.9)) / 1999.6 - 1.0).abs() < 0.02);
}

#[test]
fn channels_run_out_only_on_the_console() {
    for (program, limit) in [(0, 16), (1, 6), (2, 2)] {
        let mut song = vec![0xC7, 0, 0x81, program];
        (0..20).for_each(|i| song.extend([50 + i, 100, 96]));
        song.extend([0x80, 96, FIN]);
        assert_eq!(synth_voices(&song, Mode::Faithful, 0.2), limit);
        assert_eq!(synth_voices(&song, Mode::Clean, 0.2), 20);
    }
}

#[test]
fn loops_keep_going_and_songs_end() {
    let mut synth = synth(&project(&[60, 127, 24, 0x94, 0, 0, 0]), Mode::Faithful);
    synth.render(&mut vec![[0.0; 2]; RATE as usize * 10]);
    assert!(!synth.finished());
    // Ten seconds of 96 ticks, a hair slower as the console's clock is.
    assert!((955..=961).contains(&synth.tick()), "{}", synth.tick());
    let mut synth = self::synth(&project(&[60, 127, 24, FIN]), Mode::Faithful);
    synth.render(&mut vec![[0.0; 2]; RATE as usize]);
    assert!(synth.finished());
}

#[test]
fn starting_late_matches_playing_from_the_start() {
    let song = [0xC7, 0, 0xCA, 40, 60, 127, 96, 0x80, 24, 67, 100, 96, 0x80, 96, FIN];
    let project = project(&song);
    let mut whole = synth(&project, Mode::Clean);
    while whole.tick() < 60 {
        whole.render(&mut [[0.0; 2]]);
    }
    let mut late = synth(&project, Mode::Clean);
    late.skip_to(60);
    assert_eq!(late.active_voices(), 2);
    let mut audio = [0, 1].map(|_| vec![[0.0; 2]; 4800]);
    whole.render(&mut audio[0]);
    late.render(&mut audio[1]);
    let [a, b] = audio.map(|a| loudness(&a, 0));
    assert!((a - b).abs() < 0.02 * a, "{a} {b}");
}
