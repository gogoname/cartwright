mod common;

use std::collections::{BTreeMap, BTreeSet};

use cartwright_core::*;
use cartwright_exchange::{Export, Instruments, Progress, Style, midi, sf2};
use common::*;

const FRAME: f64 = 59.7275;

fn zone(source: Source, envelope: Envelope) -> Zone {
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
        envelope,
        hardware_length: 0,
    }
}

const ORGAN: Envelope = Envelope::Mp2k { attack: 255, decay: 0, sustain: 255, release: 0 };
const BEEP: Envelope = Envelope::Psg { attack: 0, decay: 0, sustain: 15, release: 0 };

/// Instruments: 0 sine sample, 1 square, 2 wave, 3 noise, 4 drum at a fixed key,
/// 5 fixed-rate sample, 6 fading sample, 7 decaying square.
fn project() -> Project {
    let sine: Vec<i16> =
        (0..40).map(|i| ((f64::from(i) / 40.0 * std::f64::consts::TAU).sin() * 24000.0) as i16).collect();
    let sample = |fixed_rate| Source::Sample { sample: SampleId(0), fixed_rate, reverse: false };
    let drum = Zone { fixed_key: Some(72), ..zone(sample(false), ORGAN) };
    let ramp =
        [0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF, 0xFE, 0xDC, 0xBA, 0x98, 0x76, 0x54, 0x32, 0x10];
    let zones = [
        zone(sample(false), ORGAN),
        zone(Source::Square { duty: 2, sweep: None }, BEEP),
        zone(Source::Wave { steps: ramp }, BEEP),
        zone(Source::Noise { short: false }, BEEP),
        drum,
        zone(sample(true), ORGAN),
        zone(sample(false), Envelope::Mp2k { attack: 255, decay: 245, sustain: 64, release: 200 }),
        zone(
            Source::Square { duty: 1, sweep: None },
            Envelope::Psg { attack: 0, decay: 3, sustain: 5, release: 2 },
        ),
    ];
    let spec = |param, min, max, default| ParamSpec { param, min, max, default };
    Project {
        name: "Test: game?".into(),
        source: None,
        driver: DriverProfile {
            id: "mp2k".into(),
            name: "MP2K".into(),
            ticks_per_quarter: 24,
            max_tracks: 16,
            max_sample_voices: 5,
            max_pulse_voices: 0,
            max_noise_voices: 1,
            mix_rate: 13379,
            frame_rate: FRAME,
            master_volume: 1.0,
            default_reverb: 0,
            snes: None,
            params: vec![
                spec(Param::Volume, 0, 127, 0),
                spec(Param::Pan, -64, 63, 0),
                spec(Param::PitchBend, -64, 63, 0),
                spec(Param::BendRange, 0, 127, 2),
                spec(Param::Tune, -64, 63, 0),
                spec(Param::KeyShift, -128, 127, 0),
                spec(Param::LfoSpeed, 0, 127, 22),
                spec(Param::ModDepth, 0, 127, 0),
                spec(Param::EchoVolume, 0, 255, 0),
            ],
        },
        songs: BTreeMap::new(),
        instruments: zones
            .into_iter()
            .enumerate()
            .map(|(i, zone)| {
                (
                    InstrumentId(i as u32),
                    Instrument { name: format!("I{i}"), zones: vec![zone], origin: None },
                )
            })
            .collect(),
        banks: BTreeMap::new(),
        samples: BTreeMap::from([(
            SampleId(0),
            Sample {
                name: "Sine".into(),
                rate: 40.0 * 261.6256,
                root_key: 60,
                loop_start: Some(0),
                address: None,
                pcm: sine.into(),
            },
        )]),
        warnings: Vec::new(),
    }
}

fn song(instrument: u32, keys: &[u8]) -> Song {
    let mut project = project();
    project.driver.ticks_per_quarter = 24;
    let mut song = Song::blank("Tune".into(), &project.driver, Some(InstrumentId(instrument)));
    song.tempo[0].bpm = 120.0;
    let track = &mut song.tracks[0];
    track.automation.insert(Param::Volume, vec![Point { tick: 0, value: 127 }]);
    track.notes = keys
        .iter()
        .enumerate()
        .map(|(i, key)| Note { start: i as u32 * 48, length: 40, key: *key, velocity: 127, instrument: None })
        .collect();
    song
}

fn everything(project: &Project) -> Vec<u8> {
    sf2::export(project, &project.instruments.keys().copied().collect()).unwrap()
}

/// One second for each note, from here and from the other player.
fn compare(instrument: u32, keys: &[u8]) -> Vec<(Audio, Audio)> {
    compare_at(instrument, keys, 127)
}

fn compare_at(instrument: u32, keys: &[u8], velocity: u8) -> Vec<(Audio, Audio)> {
    let project = project();
    let mut song = song(instrument, keys);
    song.tracks[0].notes.iter_mut().for_each(|note| note.velocity = velocity);
    let midi = midi::export(&project, &song, Style::Standard).unwrap();
    let seconds = keys.len() as f64;
    let (here, there) =
        (play_here(&project, &song, seconds), play_elsewhere(&everything(&project), &midi, seconds));
    let second = RATE as usize;
    here.chunks(second).zip(there.chunks(second)).map(|(a, b)| (a.to_vec(), b.to_vec())).collect()
}

#[test]
fn other_software_hears_the_right_pitch() {
    for (instrument, keys, expected) in [
        (0, vec![48, 60, 67], vec![48, 60, 67]),
        (1, vec![30, 36, 60, 77, 96], vec![36, 36, 60, 77, 96]),
        (2, vec![48, 60, 83], vec![36, 48, 71]), // The wave channel plays an octave down.
        (4, vec![40, 50], vec![72, 72]),
    ] {
        for ((here, there), key) in compare(instrument, &keys).into_iter().zip(expected) {
            // Well inside the note, where its pitch is steady.
            let (here, there) = (&here[4000..30000], &there[4000..30000]);
            let hertz = |key: f64| 440.0 * ((key - 69.0) / 12.0).exp2();
            for (who, audio) in [("here", here), ("there", there)] {
                let at = |offset: f64| strength(audio, hertz(f64::from(key) + offset));
                let near = [-0.3, 0.3, -1.0, 1.0].map(at);
                assert!(near.iter().all(|s| *s < at(0.0)), "instrument {instrument} key {key} {who}");
            }
        }
    }
}

#[test]
fn other_software_hears_the_right_balance() {
    // A player's overall volume is its own affair, but instruments should keep their
    // balance with each other.
    let ratio = |instrument, key| {
        let (here, there) = compare(instrument, &[key]).remove(0);
        loudness(&there[4000..30000]) / loudness(&here[4000..30000])
    };
    let sample = ratio(0, 60);
    for (instrument, key) in [(1, 60), (1, 90), (2, 60), (3, 40), (3, 60), (3, 76), (4, 60), (5, 60)] {
        let decibels = 20.0 * (ratio(instrument, key) / sample).log10();
        assert!(decibels.abs() < 3.0, "instrument {instrument} key {key}: {decibels:.1} dB");
    }
}

#[test]
fn other_software_hears_the_same_fades() {
    for instrument in [6, 7] {
        // Chip envelopes are matched at everyday volumes.
        let velocity = if instrument == 7 { 52 } else { 127 };
        let (here, there) = compare_at(instrument, &[60], velocity).remove(0);
        let shape = |audio: &[[f32; 2]]| -> Vec<f64> { audio.chunks(2205).map(loudness).collect() };
        let (here, there) = (shape(&here), shape(&there));
        let scale = there[2] / here[2];
        for (i, (a, b)) in here.iter().zip(&there).enumerate().skip(1) {
            let difference = (b / scale - a).abs() / here[1];
            assert!(difference < 0.12, "instrument {instrument}, {} ms: {a} {}", i * 50, b / scale);
        }
    }
}

#[test]
fn quiet_notes_stay_as_quiet() {
    let project = project();
    let mut song = song(0, &[60, 60]);
    song.tracks[0].notes[1].velocity = 32;
    let midi = midi::export(&project, &song, Style::Standard).unwrap();
    let audio = play_elsewhere(&everything(&project), &midi, 2.0);
    let second = RATE as usize;
    let ratio = loudness(&audio[second + 4000..second + 30000]) / loudness(&audio[4000..30000]);
    assert!((ratio - 32.0 / 127.0).abs() < 0.03, "{ratio}");
}

#[test]
fn midi_round_trip_keeps_everything() {
    let project = project();
    let mut song = song(0, &[60, 64, 67]);
    song.tempo.push(TempoPoint { tick: 50, bpm: 93.0 });
    let track = &mut song.tracks[0];
    track.programs.push(ProgramChange { tick: 48, program: 0, instrument: Some(InstrumentId(1)) });
    // A chord across two instruments, at uneven volumes.
    track
        .notes
        .insert(2, Note { start: 48, length: 7, key: 70, velocity: 33, instrument: Some(InstrumentId(5)) });
    let ramp = |low: i32, high: i32| -> Vec<Point> {
        (0..=8).map(|i| Point { tick: i as u32 * 5, value: low + (high - low) * i / 8 }).collect()
    };
    for spec in &project.driver.params {
        track.automation.insert(spec.param, ramp(spec.min, spec.max));
    }
    track.automation.insert(Param::KeyShift, ramp(-60, 60));
    let mut other = song.tracks[0].clone();
    other.name = "Other".into();
    other.loop_range = Some(LoopRange { start: 24, end: 700 });
    other.end = 700;
    song.tracks.push(other);

    let bytes = midi::export(&project, &song, Style::Exact).unwrap();
    let read = midi::import(&bytes, &project, "file", None, None).unwrap();
    assert!(read.remarks.is_empty(), "{:?}", read.remarks);
    assert_eq!((&read.song.name, &read.song.tempo), (&song.name, &song.tempo));
    assert_eq!(read.song.tracks.len(), 2);
    for (before, after) in song.tracks.iter().zip(&read.song.tracks) {
        assert_eq!(heard(before), heard(after));
        assert_eq!((&before.name, before.loop_range, before.end), (&after.name, after.loop_range, after.end));
        for spec in &project.driver.params {
            for tick in 0..50 {
                let value = |t: &Track| t.value_at(spec.param, tick).unwrap_or(spec.default);
                assert_eq!(value(before), value(after), "{:?} at {tick}", spec.param);
            }
        }
    }

    // The curve used for other software costs at most one step of volume.
    let bytes = midi::export(&project, &song, Style::Standard).unwrap();
    let read = midi::import(&bytes, &project, "file", None, None).unwrap();
    for (a, b) in heard(&song.tracks[0]).iter().zip(heard(&read.song.tracks[0])) {
        assert!(a.3.abs_diff(b.3) <= 1);
    }
}

#[test]
fn short_loops_are_written_out_for_other_software() {
    let project = project();
    let mut song = song(0, &[60, 64]);
    let long = &mut song.tracks[0];
    (long.loop_range, long.end) = (Some(LoopRange { start: 48, end: 240 }), 240);
    let mut short = long.clone();
    (short.loop_range, short.end) = (Some(LoopRange { start: 48, end: 144 }), 144);
    short.automation.insert(Param::Pan, vec![Point { tick: 60, value: 9 }, Point { tick: 72, value: -9 }]);
    song.tracks.push(short);
    let midi = midi::export(&project, &song, Style::Standard).unwrap();
    let read = midi::import(&midi, &project, "x", None, None).unwrap().song;
    assert_eq!(read.common_loop(), Some(Some(LoopRange { start: 48, end: 240 })));
    let starts = |t: &Track| t.notes.iter().map(|n| n.start).collect::<Vec<_>>();
    assert_eq!((starts(&read.tracks[0]), starts(&read.tracks[1])), (vec![0, 48], vec![0, 48, 144]));
    let pan = |tick| read.tracks[1].value_at(Param::Pan, tick);
    assert_eq!((pan(155), pan(156), pan(168), pan(239)), (Some(-9), Some(9), Some(-9), Some(-9)));
}

/// The SNES has settings of its own, with finer steps than MIDI's.
#[test]
fn snes_songs_come_back_from_midi() {
    let voice: &[u8] = &[
        0xE7, 32, 0xE8, 3, 40, 0xED, 101, 0xEE, 4, 200, 0xE1, 0x83, 0xE5, 90, 0xF4, 30, 0xE3, 1, 2, 241,
        0xEB, 4, 5, 6, 0xF5, 1, 40, 0xD8, 0xF7, 3, 0xF0, 1, 24, 0x7F, 0xA4, 0xF9, 2, 2, 0xA6, 0xE0, 1, 0xA7,
        0xCA, 0,
    ];
    let card = cartwright_formats::testrom::SnesCard {
        early: false,
        sets: vec![vec![vec![vec![voice.to_vec(), voice.to_vec()]]]],
        repeats: true,
        instruments: [[0, 0x8F, 0xE0, 0, 4, 0], [0x8C, 0xFF, 0xE0, 0, 1, 0]].concat(),
        drums: vec![],
        packed: false,
    };
    come_back_from_midi(card.finish());
}

#[test]
fn square_songs_come_back_from_midi() {
    let [low, high] = (0x3000u16 + 2).to_le_bytes();
    let voice = [
        0xD6, 5, 0xF0, 90, 0xF4, 200, 0xC4, 100, 0xC5, 9, 20, 0xC6, 20, 0xC7, 20, 110, 0xC8, 9, 3, 0xC9, 3,
        16, 0xCF, 0xCB, 2, 9, 0x8F, 0xCD, 8, 30, 0xD2, 0xD4, 0xDB, 9, 0xDC, 0x20, 0xDD, 3, 0xDE, 2, 0xDF, 1,
        0xE0, 20, 0xF2, 40, 0xF7, 3, 70, 0xF8, 4, 1, 0xE4, 7, 35, 0xE5, 21, 0xD3, 0xD5, 0xE1, 0xCE, 0xCC,
        0xCA, 63, 0xF6, low, high,
    ];
    let card = cartwright_formats::testrom::SquareCard {
        songs: vec![vec![voice.to_vec(), voice.to_vec()]],
        base: 0x3000,
    };
    come_back_from_midi(card.finish());
}

#[test]
fn rare_songs_come_back_from_midi() {
    let [low, high] = (cartwright_formats::testrom::RareCard::START + 2).to_le_bytes();
    let voice = [
        0x01, 1, 0x02, 90, 0xD0, 0x10, 0x8F, 0xE0, 0x0D, 4, 2, 9, 0x08, 1, 1, 20, 0xE0, 3, 0xA5, 24, 0x12, 9,
        0xA7, 24, 0x0B, 90, 0x01, 2, 0x0F, 3, 1, 4, 5, 0x10, 0x85, 0x54, 0x26, 2, 3, 4, 5, 0xA5, 9, 0x2F, 4,
        2, 4, 1, 0x02, 33, 77, 0xA9, 15, 0x30, 0x15, 60, 20, 236, 0x16, 0x11, 70, 70, 0xA8, 40, 0x17, 0x0E,
        0x0A, 0xA8, 8, 0x03, low, high,
    ];
    let card = cartwright_formats::testrom::RareCard { songs: vec![vec![voice.to_vec(), voice.to_vec()]] };
    come_back_from_midi(card.finish());
}

/// Other software only knows pitch bends, but they shouldn't come back as well.
#[test]
fn slides_become_pitch_bends() {
    // An octave up in 32 steps.
    let other = project().driver;
    let voice = vec![0x01, 1, 0x02, 90, 90, 0x10, 0xFF, 0xE0, 0x08, 0, 1, 32, 64, 0, 0x99, 64, 0];
    let card = cartwright_formats::testrom::RareCard { songs: vec![vec![voice]] };
    let rom = cartwright_formats::RomImage::from_bytes(card.finish()).unwrap();
    let (driver, candidate) = cartwright_formats::detect(&rom).unwrap();
    let project = driver.extract(&rom, &candidate, &mut |_| {}).unwrap();
    let song = project.songs.values().next().unwrap();
    let bytes = midi::export(&project, song, Style::Standard).unwrap();

    let read = midi::import(&bytes, &project, "file", song.bank, None).unwrap().song;
    assert_eq!(read.tracks[0].value_at(Param::SlideStep, 0), Some(64));
    assert!(!read.tracks[0].automation.contains_key(&Param::PitchBend));

    let elsewhere = Project { driver: other, ..project.clone() };
    let read = midi::import(&bytes, &elsewhere, "file", song.bank, None).unwrap().song;
    let bend = |tick| read.tracks[0].value_at(Param::PitchBend, tick).unwrap_or(0);
    assert_eq!(read.tracks[0].value_at(Param::BendRange, 0), Some(12));
    assert!(bend(60) >= 63 && (20..50).contains(&bend(10)), "{} {}", bend(10), bend(60));
}

fn come_back_from_midi(rom: Vec<u8>) {
    let rom = cartwright_formats::RomImage::from_bytes(rom).unwrap();
    let (driver, candidate) = cartwright_formats::detect(&rom).unwrap();
    let project = driver.extract(&rom, &candidate, &mut |_| {}).unwrap();
    let song = project.songs.values().next().unwrap();
    let bytes = midi::export(&project, song, Style::Exact).unwrap();
    let read = midi::import(&bytes, &project, "file", song.bank, None).unwrap();
    assert!(read.remarks.is_empty(), "{:?}", read.remarks);
    for (before, after) in song.tracks.iter().zip(&read.song.tracks) {
        assert_eq!(heard(before), heard(after));
        assert_eq!((before.loop_range, before.end), (after.loop_range, after.end));
        for spec in &project.driver.params {
            for tick in 0..before.end {
                let value = |t: &Track| t.value_at(spec.param, tick).unwrap_or(spec.default);
                assert_eq!(value(before), value(after), "{:?} at {tick}", spec.param);
            }
        }
    }
    let font = sf2::export(&project, &project.instruments.keys().copied().collect()).unwrap();
    let midi = midi::export(&project, song, Style::Standard).unwrap();
    assert!(loudness(&play_elsewhere(&font, &midi, 0.5)) > 0.005);
}

/// A file as another program might write it: one track, several channels.
#[test]
fn midi_from_elsewhere() {
    let mut events: Vec<u8> = Vec::new();
    for bytes in [
        &[0, 0xFF, 0x51, 3, 0x09, 0x27, 0xC0][..], // 100 BPM
        &[0, 0xFF, 0x06, 9][..],
        b"loopStart",
        &[0, 0xC0, 5],
        &[0, 0xB0, 7, 127],
        &[0, 0xB0, 64, 127], // Pedal down
        &[0, 0x90, 60, 127],
        &[0, 0x99, 36, 64], // Drum
        &[96, 60, 0],       // Running status: drum channel, unrelated key
        &[0, 0x89, 36, 0],
        &[0, 0x80, 60, 0], // Held by the pedal
        &[96, 0xB0, 64, 0],
        &[1, 0x90, 62, 100], // Off the console's grid
        &[95, 0x90, 62, 0],
        &[0, 0xFF, 0x06, 7][..],
        b"loopEnd",
        &[0, 0xFF, 0x2F, 0],
    ] {
        events.extend(bytes);
    }
    let mut file = b"MThd\0\0\0\x06\0\0\0\x01\0\x60MTrk".to_vec();
    file.extend((events.len() as u32).to_be_bytes());
    file.extend(events);

    let mut project = project();
    let programs = BTreeMap::from([(4, InstrumentId(4)), (5, InstrumentId(1))]);
    project.banks.insert(BankId(0), Bank { name: "B".into(), programs, address: None });
    // Make the drum a real kit.
    let kit = &mut project.instruments.get_mut(&InstrumentId(4)).unwrap().zones;
    (kit[0].key_high, kit[0].fixed_key) = (63, Some(72));
    let upper = Zone { key_low: 64, key_high: 127, ..kit[0].clone() };
    kit.push(upper);

    let read = midi::import(&file, &project, "My file", Some(BankId(0)), Some(InstrumentId(0))).unwrap();
    let song = &read.song;
    assert_eq!((song.name.as_str(), song.tempo[0].bpm), ("My file", 100.0));
    assert_eq!(read.remarks.len(), 2, "{:?}", read.remarks);
    let [melody, drums] = song.tracks.as_slice() else { panic!("{} tracks", song.tracks.len()) };
    let notes = |t: &Track| t.notes.iter().map(|n| (n.start, n.length, n.key)).collect::<Vec<_>>();
    assert_eq!(notes(melody), [(0, 48, 60), (48, 24, 62)]);
    assert_eq!(notes(drums), [(0, 24, 36)]);
    assert_eq!((melody.instrument_at(0), melody.programs[0].program), (Some(InstrumentId(1)), 5));
    assert_eq!(drums.instrument_at(0), Some(InstrumentId(4)));
    assert_eq!(song.common_loop(), Some(Some(LoopRange { start: 0, end: 72 })));
    assert_eq!(melody.value_at(Param::Volume, 0), Some(127));
    assert_eq!(drums.notes[0].velocity, 32, "volumes follow the usual curve");
}

#[test]
fn damaged_midi_is_refused_politely() {
    let project = project();
    let good = midi::export(&project, &song(0, &[60, 64]), Style::Standard).unwrap();
    for length in 0..good.len() {
        // Cut short anywhere, it must give an answer rather than crash.
        let _ = midi::import(&good[..length], &project, "x", None, None);
    }
    for i in 0..good.len() {
        for value in [0, 0x7F, 0x80, 0xFF] {
            let mut bad = good.clone();
            bad[i] = value;
            let _ = midi::import(&bad, &project, "x", None, None);
        }
    }
    assert!(midi::import(b"RIFF....", &project, "x", None, None).is_err());
}

#[test]
fn batch_export() {
    let mut project = project();
    for id in 0..3 {
        let mut song = song(id, &[60]);
        song.name = if id == 2 { "Other/song".into() } else { "Tune".into() };
        song.set_loop(None);
        song.tracks[0].end = 48;
        project.songs.insert(SongId(id), song);
    }
    let folder = std::env::temp_dir().join(format!("cartwright-export-{}", std::process::id()));
    let export = Export {
        songs: vec![SongId(0), SongId(1), SongId(2), SongId(99)],
        folder: folder.clone(),
        wav: Some(Default::default()),
        midi: Some(Style::Standard),
        sf2: Some(Instruments::Used),
    };
    let bank = std::sync::Arc::new(cartwright_engine::SoundBank::new(&project));
    let progress = Progress::default();
    let outcome = export.run(&project, &bank, &progress).unwrap();
    assert_eq!((outcome.files.len(), outcome.failed.len()), (7, 0));
    assert_eq!(outcome.files, export.paths(&project));
    let names: BTreeSet<String> =
        std::fs::read_dir(&folder).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).collect();
    assert!(names.contains("Test_ game_ - Tune (0).wav") && names.contains("Test_ game_ - Tune (1).mid"));
    assert!(names.contains("Test_ game_ - Other_song.mid") && names.contains("Test_ game_.sf2"));

    progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(export.run(&project, &bank, &progress).unwrap().files.is_empty());
    std::fs::remove_dir_all(folder).unwrap();
}
