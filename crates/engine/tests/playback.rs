use std::sync::Arc;

use cartwright_core::*;
use cartwright_engine::{Mode, RenderOptions, Sequence, SoundBank, Synth, render};
use cartwright_formats::testrom::{TestRom, voice};
use cartwright_formats::{RomImage, detect};

const RATE: u32 = 48_000;

/// Programs: 0 looped sine (100 Hz at middle C), 1 square, 2 short one-shot sample.
fn project(track: &[u8]) -> Project {
    let mut rom = TestRom::default();
    let sine: Vec<i8> =
        (0..80).map(|i| ((f64::from(i) / 80.0 * std::f64::consts::TAU).sin() * 100.0) as i8).collect();
    let sine = rom.sample(8000, Some(0), &sine);
    let click = rom.sample(8000, None, &[100; 80]);
    let voices = rom.add(
        &[
            voice(0, 60, 0, 0, sine, [255, 0, 255, 0]),
            voice(2, 60, 0, 0, 2, [0, 0, 15, 0]),
            voice(0, 60, 0, 0, click, [255, 0, 255, 0]),
        ]
        .concat(),
    );
    let track = rom.add(track);
    rom.song(voices, 0, &[track]);
    rom.song(voices, 0, &[track]);
    let rom = RomImage::from_bytes(rom.finish()).unwrap();
    let (driver, candidate) = detect(&rom).unwrap();
    driver.extract(&rom, &candidate, &mut |_| {}).unwrap()
}

fn synth(project: &Project, mode: Mode) -> Synth {
    let bank = Arc::new(SoundBank::new(project));
    let sequence = Arc::new(Sequence::new(project, &project.songs[&SongId(0)], &bank));
    Synth::new(&project.driver, bank, sequence, RATE, mode)
}

fn play(project: &Project, mode: Mode, seconds: f64) -> Vec<[f32; 2]> {
    let mut out = vec![[0.0; 2]; (seconds * f64::from(RATE)) as usize];
    synth(project, mode).render(&mut out);
    out
}

fn rms(audio: &[[f32; 2]], side: usize) -> f32 {
    (audio.iter().map(|s| s[side] * s[side]).sum::<f32>() / audio.len() as f32).sqrt()
}

/// Strength of one frequency, 1.0 being a full-scale sine.
fn strength(audio: &[[f32; 2]], hertz: f64) -> f64 {
    let (mut re, mut im) = (0.0, 0.0);
    for (i, sample) in audio.iter().enumerate() {
        let angle = i as f64 * hertz / f64::from(RATE) * std::f64::consts::TAU;
        re += f64::from(sample[0]) * angle.cos();
        im += f64::from(sample[0]) * angle.sin();
    }
    re.hypot(im) * 2.0 / audio.len() as f64
}

/// Volume 127, then a note held for four beats.
fn held(program: u8, key: u8) -> [u8; 10] {
    [0xBD, program, 0xBE, 127, 0xFF, key, 127, 0xB0, 0xB0, 0xB1]
}

#[test]
fn samples_and_squares_play_in_tune() {
    for mode in [Mode::Faithful, Mode::Clean] {
        for (program, key, hertz) in [(0, 60, 100.0), (0, 72, 200.0), (0, 84, 400.0), (1, 69, 440.0)] {
            let audio = play(&project(&held(program, key)), mode, 1.0);
            let right = strength(&audio, hertz);
            for wrong in [hertz * 0.97, hertz * 1.03, hertz * 2.0] {
                assert!(right > 20.0 * strength(&audio, wrong), "{mode:?} program {program} key {key}");
            }
        }
    }
}

#[test]
fn both_modes_are_equally_loud() {
    let project = project(&held(0, 60));
    let [faithful, clean] = [Mode::Faithful, Mode::Clean].map(|m| rms(&play(&project, m, 1.0), 0));
    assert!((faithful / clean - 1.0).abs() < 0.05, "{faithful} {clean}");
    // Amplitude 100 of 128, halved by centre pan.
    assert!((clean - 100.0 / 128.0 * 0.5 / 2f32.sqrt()).abs() < 0.02, "{clean}");
}

#[test]
fn timing_follows_the_screen_refresh() {
    // At 150 BPM a beat is 24 frames. The click comes after four beats.
    let audio = play(&project(&[0xBE, 127, 0xBD, 2, 0xB0, 0xD4, 60, 127, 0x8C, 0xB1]), Mode::Faithful, 3.0);
    let start = audio.iter().position(|s| s[0].abs() > 0.05).unwrap() as f64 / f64::from(RATE);
    assert!((start - 96.0 / 59.7275).abs() < 0.001, "{start}");
}

#[test]
fn panning() {
    let audio =
        |pan| play(&project(&[0xBD, 0, 0xBE, 127, 0xBF, pan, 0xFF, 60, 127, 0xB0, 0xB1]), Mode::Clean, 0.5);
    let left = audio(0);
    assert!(rms(&left, 0) > 0.2 && rms(&left, 1) < 0.01);
    let right = audio(127);
    assert!(rms(&right, 1) > 0.2 && rms(&right, 0) < 0.01);
}

#[test]
fn faithful_mode_limits_voices() {
    let chord = [0xBD, 0, 0xBE, 40, 0xFF, 60, 127, 0xFF, 64, 0xFF, 67, 0xFF, 72, 0xB0, 0xB1];
    let mut project = project(&chord);
    project.driver.max_sample_voices = 2;
    let voices = |mode| {
        let mut synth = synth(&project, mode);
        synth.render(&mut [[0.0; 2]; 4800]);
        synth.active_voices()
    };
    assert_eq!(voices(Mode::Faithful), 2);
    assert_eq!(voices(Mode::Clean), 4);
}

#[test]
fn songs_end_and_loops_fade() {
    let mut project = project(&held(1, 60));
    let bank = Arc::new(SoundBank::new(&project));
    let options = RenderOptions { loops: 3, fade_seconds: 1.0, ..Default::default() };
    let length = |project: &Project| {
        let audio = render(project, &bank, &project.songs[&SongId(0)], &options);
        assert!(audio.last().unwrap()[0].abs() < 1e-3);
        audio.len() as f64 / f64::from(RATE)
    };
    // 192 ticks at one per frame, then a second for the tail.
    assert!((length(&project) - (192.0 / 59.7275 + 1.0)).abs() < 0.1);
    let song = project.songs.get_mut(&SongId(0)).unwrap();
    song.tracks[0].loop_range = Some(LoopRange { start: 96, end: 192 });
    assert!((length(&project) - (384.0 / 59.7275 + 1.0)).abs() < 0.1);
}

#[test]
fn output_does_not_depend_on_block_size() {
    let project = project(&held(0, 61));
    for mode in [Mode::Faithful, Mode::Clean] {
        let whole = play(&project, mode, 0.5);
        let mut synth = synth(&project, mode);
        let mut pieces = vec![[0.0; 2]; whole.len()];
        for block in pieces.chunks_mut(37) {
            synth.render(block);
        }
        assert!(whole == pieces);
    }
}

/// A busy looping song: settings, tempo and instrument all change late in the loop.
fn changing_loop() -> Project {
    let mut project = project(&held(0, 60));
    let song = project.songs.get_mut(&SongId(0)).unwrap();
    let instruments: Vec<InstrumentId> = project.instruments.keys().copied().collect();
    let point = |tick, value| Point { tick, value };
    let track = &mut song.tracks[0];
    track.notes = (0..12)
        .map(|i| Note { start: i * 12, length: 10, key: 60 + i as u8, velocity: 100, instrument: None })
        .collect();
    track.programs = vec![
        ProgramChange { tick: 0, program: 0, instrument: Some(instruments[0]) },
        ProgramChange { tick: 100, program: 1, instrument: Some(instruments[1]) },
    ];
    track.automation = [
        (Param::Volume, vec![point(0, 100), point(50, 60), point(120, 90)]),
        (Param::ModDepth, vec![point(30, 20)]),
        (Param::LfoSpeed, vec![point(0, 22)]),
    ]
    .into();
    (track.loop_range, track.end) = (Some(LoopRange { start: 24, end: 144 }), 144);
    song.tempo = vec![TempoPoint { tick: 0, bpm: 150.0 }, TempoPoint { tick: 96, bpm: 75.0 }];
    project
}

#[test]
fn swapping_in_the_same_song_changes_nothing() {
    let project = changing_loop();
    let bank = Arc::new(SoundBank::new(&project));
    let sequence = || Arc::new(Sequence::new(&project, &project.songs[&SongId(0)], &bank));
    for mode in [Mode::Faithful, Mode::Clean] {
        let mut expected = vec![[0.0; 2]; RATE as usize * 9];
        synth(&project, mode).render(&mut expected);
        let mut swapped = synth(&project, mode);
        let mut out = vec![[0.0; 2]; expected.len()];
        for block in out.chunks_mut(977) {
            swapped.replace_sequence(sequence());
            swapped.render(block);
        }
        assert!(out == expected, "{mode:?}");
    }
}

#[test]
fn starting_inside_a_note_plays_the_rest_of_it() {
    // A note of 96 ticks from 0, in tune wherever it's joined.
    for (program, hertz) in [(0, 100.0), (1, 261.6)] {
        for mode in [Mode::Faithful, Mode::Clean] {
            let project = project(&held(program, 60));
            let mut whole = vec![[0.0; 2]; RATE as usize];
            synth(&project, mode).render(&mut whole);
            for tick in [1, 40, 80] {
                let mut late = synth(&project, mode);
                late.skip_to(tick);
                assert_eq!(late.tick(), tick);
                let mut audio = vec![[0.0; 2]; 4800];
                late.render(&mut audio);
                let (heard, expected) = (strength(&audio, hertz), strength(&whole[9600..14400], hertz));
                assert!((heard / expected - 1.0).abs() < 0.1, "{mode:?} program {program} from {tick}");
            }
            // It still ends on time, and starting where it ends is silent.
            let mut late = synth(&project, mode);
            late.skip_to(90);
            late.render(&mut whole);
            assert!(rms(&whole[24_000..], 0) < 0.01);
            let mut after = synth(&project, mode);
            after.skip_to(96);
            assert_eq!(after.active_voices(), 0);
        }
    }
}

#[test]
fn starting_late_matches_playing_from_the_start() {
    let project = changing_loop();
    let song = &project.songs[&SongId(0)];
    let end = song.end();
    for tick in (1..u64::from(end) * 3).step_by(7) {
        let mut played = synth(&project, Mode::Clean);
        while played.tick() < tick {
            played.render(&mut [[0.0; 2]]);
        }
        let mut jumped = synth(&project, Mode::Clean);
        jumped.skip_to(played.tick());
        if jumped.active_voices() == 0 {
            continue; // Starting between notes, or just as one ends, is silent.
        }
        // Notes already released may still ring in the one played throughout.
        assert!(jumped.active_voices() <= played.active_voices(), "at {tick}");
        let mut audio = [0, 1].map(|_| vec![[0.0; 2]; 2400]);
        played.render(&mut audio[0]);
        jumped.render(&mut audio[1]);
        let (a, b) = (rms(&audio[0], 0), rms(&audio[1], 0));
        assert!((a - b).abs() < 0.05, "at {tick}: {a} {b}");
    }
}

#[test]
fn tempo_changes_repeat_with_the_loop() {
    let mut project = changing_loop();
    let ticks = |project: &Project, seconds: f64| {
        let mut synth = synth(project, Mode::Faithful);
        synth.render(&mut vec![[0.0; 2]; (seconds * f64::from(RATE)) as usize]);
        synth.tick()
    };
    // The slow half follows the song round, until something speeds it up again.
    let slow = ticks(&project, 10.0);
    project.songs.get_mut(&SongId(0)).unwrap().tempo.insert(1, TempoPoint { tick: 24, bpm: 150.0 });
    let fast = ticks(&project, 10.0);
    // 597 frames: 192 for the first 144 ticks. Then two frames a tick, or 168 frames
    // for each pass of 120 ticks.
    assert!(slow.abs_diff(346) <= 2, "{slow}");
    assert!(fast.abs_diff(453) <= 2, "{fast}");
}

/// Loudness through a busy song, as approved by ear. A change here is a change in
/// how every game sounds, so it should only ever be deliberate.
#[test]
fn sound_matches_the_approved_reference() {
    let project = changing_loop();
    let levels = |mode| -> Vec<i32> {
        let audio = play(&project, mode, 4.0);
        audio.chunks(RATE as usize / 4).map(|part| (rms(part, 0) * 10_000.0).round() as i32).collect()
    };
    let near = |a: &[i32], b: &[i32]| a.len() == b.len() && a.iter().zip(b).all(|(a, b)| (a - b).abs() <= 10);
    let (faithful, clean) = (levels(Mode::Faithful), levels(Mode::Clean));
    assert!(near(&faithful, &FAITHFUL) && near(&clean, &CLEAN), "{faithful:?}\n{clean:?}");
}

const FAITHFUL: [i32; 16] =
    [1493, 1496, 1496, 1014, 869, 877, 877, 827, 813, 940, 1314, 1146, 1134, 1328, 1136, 1192];
const CLEAN: [i32; 16] =
    [1415, 1458, 1458, 983, 824, 855, 855, 827, 813, 940, 1314, 1146, 1134, 1328, 1136, 1192];
