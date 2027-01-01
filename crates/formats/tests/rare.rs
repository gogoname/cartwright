use cartwright_core::*;
use cartwright_formats::testrom::RareCard;
use cartwright_formats::{RomImage, detect};

fn extract(voices: &[&[u8]]) -> Project {
    let songs = vec![voices.iter().map(|v| v.to_vec()).collect()];
    let rom = RomImage::from_bytes(RareCard { songs }.finish()).unwrap();
    let (driver, candidate) = detect(&rom).expect("driver not detected");
    assert_eq!(driver.id(), "rare");
    driver.extract(&rom, &candidate, &mut |_| {}).unwrap()
}

fn song(voices: &[&[u8]]) -> Song {
    let project = extract(voices);
    assert!(project.warnings.is_empty(), "{:?}", project.warnings);
    project.songs[&SongId(0)].clone()
}

fn spans(track: &Track) -> Vec<(u32, u32, u8)> {
    track.notes.iter().map(|n| (n.start, n.length, n.key)).collect()
}

fn points(track: &Track, param: Param) -> Vec<(u32, i32)> {
    track.automation.get(&param).map_or(Vec::new(), |l| l.iter().map(|p| (p.tick, p.value)).collect())
}

/// The driver's lowest note, a C.
const C: u8 = 0x81;
const REST: u8 = 0x80;
const END: u8 = 0;

#[test]
fn notes_end_a_tick_early() {
    // With lengths of their own, then a fixed one, then one of two bytes.
    let voice = [1, 1, C, 24, REST, 8, C + 2, 1, 6, 12, C + 4, REST, C, 7, 0x2B, C, 1, 4, 0x2C, C, 8, END];
    let song = song(&[&voice]);
    let expected = [(0, 23, 48), (32, 1, 50), (33, 11, 52), (57, 11, 48), (69, 259, 48), (329, 7, 48)];
    assert_eq!(spans(&song.tracks[0]), expected);
    assert_eq!((song.end(), song.loops(), song.tempo.len()), (337, false, 1));
    assert!((song.tempo[0].bpm - 120.0).abs() < 0.2);
}

#[test]
fn parts_repeat_inside_others() {
    // Three times C and twice D.
    let [outer, inner] = [7, 13].map(|by| (RareCard::START + by).to_le_bytes());
    let voice =
        [&[1, 1, 4, 3, outer[0], outer[1], END][..], &[C, 4, 4, 2, inner[0], inner[1], 5], &[C + 2, 4, 5]];
    // The inner call is 6 bytes long, and its return comes straight after.
    let mut bytes = voice.concat();
    let inner = (RareCard::START + 14).to_le_bytes();
    bytes[11..13].copy_from_slice(&inner);
    let song = song(&[&bytes]);
    let keys: Vec<u8> = song.tracks[0].notes.iter().map(|n| n.key).collect();
    assert_eq!(keys, [48, 50, 50].repeat(3));
}

#[test]
fn loops_start_where_they_sound_the_same() {
    // The first loop begins with the same volume each time, the second doesn't. Notes
    // that are transposed for the first time in the loop's second half differ too.
    let back = |by: u16| (RareCard::START + by).to_le_bytes();
    let ([a, b], [c, d]) = (back(2), back(5));
    let same = [1, 1, 2, 90, 90, C, 8, 2, 60, 60, C, 8, 3, a, b];
    let differs = [1, 1, 2, 90, 90, C, 8, 2, 60, 60, C, 8, 3, c, d];
    let song = song(&[&same, &[&differs[..13], &back(5 + same.len() as u16)].concat()]);
    assert_eq!(song.tracks[0].loop_range, Some(LoopRange { start: 0, end: 16 }));
    assert_eq!(points(&song.tracks[0], Param::Volume), [(0, 90), (8, 60)]);
    assert_eq!(song.tracks[1].loop_range, Some(LoopRange { start: 16, end: 32 }));
    assert_eq!(points(&song.tracks[1], Param::Volume), [(0, 90), (8, 60)]);
}

#[test]
fn settings_wait_for_the_next_note() {
    let voice = [
        1, 1, 2, 90, 0xD3, C, 8, 0x10, 0x8A, 0x53, 0x0F, 6, 2, 0xFC, 9, REST, 8, C, 8, 8, 1, 2, 30, 0xF0, 4,
        C, 8, 9, 1, 2, 30, 0xF0, 4, C, 8, 0x26, 1, 2, 30, 5, C, 8, 0x0A, 0x0E, C, 8, END,
    ];
    let song = song(&[&voice]);
    let track = &song.tracks[0];
    // Half the volume and upside down on the right.
    assert_eq!(points(track, Param::Volume), [(0, 90)]);
    assert_eq!(points(track, Param::Pan), [(0, -63)]);
    assert_eq!(points(track, Param::Surround), [(0, 2)]);
    assert_eq!(points(track, Param::ModDepth), [(16, 4), (48, 0)]);
    assert_eq!(points(track, Param::LfoSpeed), [(16, 6)]);
    assert_eq!(points(track, Param::LfoDelay), [(16, 9)]);
    assert_eq!(points(track, Param::SlideStep), [(24, -16), (32, 16), (40, -5), (48, 0)]);
    assert_eq!(points(track, Param::SlideLength), [(24, 30), (40, 60)]);
    assert_eq!(points(track, Param::SlideBack), [(24, 4), (40, 30)]);
}

#[test]
fn tunings_make_instruments() {
    // Two octaves of the usual tuning, and another that is a semitone and a half lower.
    let voice = [
        1,
        1,
        0x12,
        20,
        C + 12,
        8,
        0x13,
        12,
        C + 12,
        8,
        C + 14,
        8,
        1,
        1,
        0x12,
        0xB0,
        0x13,
        2,
        C + 12,
        8,
        1,
        2,
        C + 12,
        8,
        END,
    ];
    let project = extract(&[&voice]);
    let track = &project.songs[&SongId(0)].tracks[0];
    let instruments: Vec<&Instrument> =
        track.programs.iter().map(|p| &project.instruments[&p.instrument.unwrap()]).collect();
    let names: Vec<&str> = instruments.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, ["Sampled 001", "Sampled 001 retuned 1", "Sampled 002"]);
    let keys: Vec<u8> = track.notes.iter().map(|n| n.key).collect();
    assert_eq!(keys[..4], [60, 72, 74, 60]);
    // Each still plays at the pitch the song asks for.
    let pitch = |i: usize, number: usize| {
        let zone = &instruments[number].zones[0];
        let Source::Sample { sample, .. } = zone.source else { panic!("not a sample") };
        let sample = &project.samples[&sample];
        let root = zone.root_key.unwrap_or(sample.root_key);
        let semitones = f64::from(keys[i]) - f64::from(root);
        zone.rate.unwrap_or(sample.rate) * (semitones / 12.0).exp2()
    };
    let wanted = |semitone: i32, tune: f64| {
        32_000.0 * (1.0 + tune / 1024.0) * (f64::from(semitone - 37) / 12.0).exp2()
    };
    for (found, wanted) in [(pitch(0, 0), wanted(13, 20.0)), (pitch(1, 0), wanted(25, 20.0))] {
        assert!((found / wanted - 1.0).abs() < 1e-9, "{found} {wanted}");
    }
    assert!((pitch(3, 1) / wanted(15, -80.0) - 1.0).abs() < 1e-9);
}

#[test]
fn the_whole_song_has_settings() {
    let voices: [&[u8]; 2] = [
        &[1, 1, 0x11, 50, 50, 0x15, 60, 20, 0xEC, 0x16, C, 8, 0x17, 0x0B, 100, C, 8, 0x0C, 10, C, 8, END],
        &[0x18, 127, 1, 2, 3, 4, 5, 6, 7, 1, 2, 0x2E, 1, C, 8, END],
    ];
    let project = extract(&voices);
    let song = &project.songs[&SongId(0)];
    let track = &song.tracks[0];
    assert_eq!(points(track, Param::MasterVolume), [(0, 50)]);
    assert_eq!(points(track, Param::EchoFeedback), [(0, 60)]);
    assert_eq!(
        (points(track, Param::EchoLeft), points(track, Param::EchoRight)),
        (vec![(0, 20)], vec![(0, -20)])
    );
    assert_eq!(points(track, Param::EchoSend), [(0, 1), (8, 0)]);
    let tempo: Vec<_> = song.tempo.iter().map(|t| (t.tick, (t.bpm * 256.0 / 150.0).round())).collect();
    assert_eq!(tempo, [(0, 205.0), (8, 100.0), (16, 110.0)]);
    let filters = &project.driver.snes.as_ref().unwrap().echo_filters;
    assert_eq!(filters[..], [[127, 1, 2, 3, 4, 5, 6, 7]]);
    assert_eq!(song.tracks[1].raw.len(), 1);
}

#[test]
fn damaged_songs_do_no_harm() {
    // Any commands with any arguments, without an end.
    let mut seed = 1u32;
    for _ in 0..40 {
        let voice = (0..300).map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let byte = (seed >> 24) as u8;
            if byte == END { C } else { byte }
        });
        extract(&[&voice.collect::<Vec<u8>>()]);
    }
}
