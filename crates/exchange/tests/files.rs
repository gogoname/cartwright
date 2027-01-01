mod common;

use std::collections::BTreeMap;

use cartwright_core::*;
use cartwright_exchange::{Style, midi};
use common::*;

const FRAME: f64 = 59.7275;

fn zone(source: Source, envelope: Envelope) -> Zone {
    Zone {
        key_low: 0,
        key_high: 127,
        velocity_low: 0,
        velocity_high: 127,
        fixed_key: None,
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
            mix_rate: 13379,
            frame_rate: FRAME,
            master_volume: 1.0,
            default_reverb: 0,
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
