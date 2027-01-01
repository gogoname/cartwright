use cartwright_core::*;
use cartwright_formats::testrom::{TestCard, sound, wave16};
use cartwright_formats::{RomImage, detect};

const ENVELOPE: [u8; 4] = [127, 127, 127, 127];
const FIN: u8 = 0xFF;

fn extract(data: Vec<u8>) -> Project {
    let rom = RomImage::from_bytes(data).unwrap();
    let (driver, candidate) = detect(&rom).expect("driver not detected");
    driver.extract(&rom, &candidate, &mut |_| {}).unwrap()
}

/// Program 0 loops for ever; program 1 is a sample of a tenth of a second.
fn card(songs: &[&[u8]]) -> TestCard {
    TestCard {
        songs: songs.iter().map(|s| s.to_vec()).collect(),
        waves: vec![wave16(Some(2), &[0, 100, 200, -300]), wave16(None, &[1000; 800])],
        instruments: vec![(1, sound(0, 60, ENVELOPE, 64)), (1, sound(1, 60, ENVELOPE, 64))],
        names: vec![],
    }
}

fn song(bytes: &[u8]) -> Song {
    let project = extract(card(&[bytes]).finish());
    assert!(project.warnings.iter().all(|w| w.contains("one version")), "{:?}", project.warnings);
    project.songs[&SongId(0)].clone()
}

fn spans(track: &Track) -> Vec<(u32, u32, u8)> {
    track.notes.iter().map(|n| (n.start, n.length, n.key)).collect()
}

#[test]
fn notes_wait_only_when_told_to() {
    let song =
        song(&[60, 100, 24, 62, 90, 12, 0xC7, 0, 64, 80, 48, 65, 80, 0x81, 0x00, 0x80, 0x82, 0x00, FIN]);
    // Lengths of 0x81 0x00 and 0x82 0x00 are 128 and 256.
    assert_eq!(spans(&song.tracks[0]), [(0, 24, 60), (24, 12, 62), (36, 48, 64), (36, 128, 65)]);
    assert_eq!(song.tracks[0].end, 36 + 256);
    assert_eq!((song.volume, song.priority, song.ticks_per_quarter), (100, 64, 48));
    assert_eq!(song.origin.unwrap().player, 1);
}

#[test]
fn every_setting() {
    let bytes = [
        0xFE, 1, 0, 0xE1, 140, 0, 0xC0, 0, 0xC1, 90, 0xC2, 100, 0xC3, 0xFE, 0xC4, 0x80, 0xC5, 12, 0xC6, 70,
        0xCA, 20, 0xCB, 30, 0xCC, 1, 0xCD, 3, 0xCF, 40, 0xD0, 1, 0xD1, 2, 0xD2, 3, 0xD3, 255, 0xD5, 110,
        0xE0, 10, 0, 0xE3, 0xC0, 0xFF, 0xC9, 50, 0x80, 48, FIN,
    ];
    let song = song(&bytes);
    let first = |param| song.tracks[0].automation[&param][0].value;
    use Param::*;
    let expected = [
        (Pan, -64),
        (Volume, 90),
        (MasterVolume, 100),
        (KeyShift, -2),
        (PitchBend, -128),
        (BendRange, 12),
        (Priority, 70),
        (ModDepth, 20),
        (LfoSpeed, 30),
        (ModType, 1),
        (ModRange, 3),
        (PortamentoTime, 40),
        (Attack, 1),
        (Decay, 2),
        (Sustain, 3),
        (Release, -1),
        (Expression, 110),
        (LfoDelay, 10),
        (Sweep, -64),
        (PortamentoKey, 48),
        (Portamento, 1),
    ];
    for (param, value) in expected {
        assert_eq!(first(param), value, "{param:?}");
    }
    assert_eq!(song.tempo[0].bpm, 140.0);
}

#[test]
fn tracks_calls_repeats_and_loops_unfold() {
    let bytes = [
        0x93, 3, 24, 0, 0, // track 4 starts at 24
        0x80, 12, // 5
        0x95, 20, 0, 0, // 7: call the pattern, the loop's start
        0xD4, 2, 50, 100, 6, 0xFC, // 11: twice
        0x94, 7, // 17: back to 7
        0, // the jump's last bytes are shared with a filler
    ];
    let mut bytes = bytes.to_vec();
    bytes.push(0); // ends the jump at 21
    bytes.truncate(21);
    // The pattern can't sit at 20 then, so place it and the other track after.
    let pattern = bytes.len() as u8;
    bytes[8] = pattern;
    bytes.extend([40, 100, 6, 0xFD]);
    bytes[2] = bytes.len() as u8;
    bytes.extend([72, 100, 48, FIN]);
    let song = song(&bytes);
    assert_eq!(song.tracks.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["Track 1", "Track 4"]);
    assert_eq!(spans(&song.tracks[0]), [(12, 6, 40), (18, 6, 50), (24, 6, 50)]);
    assert_eq!(song.tracks[0].loop_range, Some(LoopRange { start: 12, end: 30 }));
    assert_eq!(spans(&song.tracks[1]), [(0, 48, 72)]);
}

#[test]
fn sums_decide_what_plays() {
    // Counts to three, playing a note each time, then a random and a variable note.
    let bytes = [
        0xB0, 0, 0, 0, // 0: v0 = 0
        60, 100, 6, // 4: loop
        0xB1, 0, 1, 0, // v0 += 1
        0xBC, 0, 3, 0, // v0 < 3?
        0xA2, 0x94, 4, 0, 0, // if so, again
        0xA0, 61, 100, 10, 0, 20, 0, // 10 to 20 ticks
        0xA1, 62, 100, 0, // v0 ticks
        FIN,
    ];
    let song = song(&bytes);
    assert_eq!(spans(&song.tracks[0]), [(0, 6, 60), (6, 6, 60), (12, 6, 60), (18, 15, 61), (33, 3, 62)]);
    assert_eq!(song.tracks[0].loop_range, None);
    assert!(!song.tracks[0].raw.is_empty(), "the originals are kept");
}

#[test]
fn joined_notes_last_until_the_next_one() {
    let joined =
        song(&[0xC7, 0, 0xC8, 1, 60, 100, 0, 0x80, 24, 62, 100, 0, 0x80, 24, 0xC8, 0, 0x80, 24, FIN]);
    assert_eq!(spans(&joined.tracks[0]), [(0, 24, 60), (24, 24, 62)]);
    assert_eq!(joined.tracks[0].automation[&Param::Legato].len(), 2);
}

#[test]
fn songs_that_never_end_are_cut_short() {
    // Counts upwards for ever, so it never returns to where it was.
    let project = extract(card(&[&[0x80, 1, 0xB1, 0, 1, 0, 0x94, 0, 0, 0]]).finish());
    assert!(project.warnings.iter().any(|w| w.contains("cut short")), "{:?}", project.warnings);
}

#[test]
fn damage_never_crashes() {
    let bytes = [
        0x93, 1, 12, 0, 0, 0x81, 1, 60, 100, 0, 0xFF, 0, 0xD4, 3, 60, 100, 6, 0xFC, 0xB6, 0, 9, 0, 0xA2,
        0x94, 12, 0, 0, FIN,
    ];
    let mut card = card(&[&bytes, &[0x95, 0, 0, 0], &[0x94, 0, 0, 0]]);
    card.names = vec!["A", "B", "C"];
    let good = card.finish();
    extract(good.clone());
    let mut state = 1u32;
    let mut random = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state as usize
    };
    for _ in 0..3000 {
        let mut bad = good.clone();
        for _ in 0..1 + random() % 6 {
            let at = 0x200 + random() % (bad.len() - 0x200);
            bad[at] = if random() % 3 == 0 { 0xFF } else { random() as u8 };
        }
        if random() % 8 == 0 {
            bad.truncate(0x200 + random() % (bad.len() - 0x200));
        }
        let rom = RomImage::from_bytes(bad).unwrap();
        if let Some((driver, candidate)) = detect(&rom) {
            let _ = driver.extract(&rom, &candidate, &mut |_| {});
        }
    }
}
