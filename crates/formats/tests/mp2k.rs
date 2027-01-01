use cartwright_core::*;
use cartwright_formats::testrom::{TestRom, voice};
use cartwright_formats::{RomImage, detect};

const FINE: u8 = 0xB1;
const ENVELOPE: [u8; 4] = [255, 0, 255, 165];

fn extract(data: Vec<u8>) -> Project {
    let rom = RomImage::from_bytes(data).unwrap();
    let (driver, candidate) = detect(&rom).expect("driver not detected");
    driver.extract(&rom, &candidate, &mut |_| {}).unwrap()
}

fn with_pointers(parts: &[&[u8]], pointers: &[u32]) -> Vec<u8> {
    let mut bytes = parts[0].to_vec();
    for (part, pointer) in parts[1..].iter().zip(pointers) {
        bytes.extend_from_slice(&pointer.to_le_bytes());
        bytes.extend_from_slice(part);
    }
    bytes
}

/// A ROM whose first song has the given tracks and one simple instrument.
fn song_rom(build: impl FnOnce(&mut TestRom) -> Vec<u32>) -> Vec<u8> {
    let mut rom = TestRom::default();
    let sample = rom.sample(8000, None, &[0, 50, -50, 0]);
    let voices =
        rom.add(&[voice(0, 60, 0, 0, sample, ENVELOPE), voice(1, 60, 0, 0, 2, [0, 0, 15, 0])].concat());
    let tracks = build(&mut rom);
    rom.song(voices, 0, &tracks);
    let filler = rom.add(&[0xBD, 0, 0xD0, 60, 100, 0x81, FINE]);
    rom.song(voices, 0, &[filler]);
    rom.finish()
}

fn track(bytes: &[u8]) -> (Song, Project) {
    let project = extract(song_rom(|rom| vec![rom.add(bytes)]));
    (project.songs[&SongId(0)].clone(), project)
}

fn spans(track: &Track) -> Vec<(u32, u32, u8, u8)> {
    track.notes.iter().map(|n| (n.start, n.length, n.key, n.velocity)).collect()
}

#[test]
fn notes_waits_and_running_status() {
    let bytes = [
        0xBD, 0, 0xD3, 60, 100, // 4 ticks
        0x84, 62, // key only, reusing the note command
        0x84, 64, 90, 3, // three extra ticks
        0x87, 0xD0, // repeats key and velocity
        0x98, FINE,
    ];
    let (song, project) = track(&bytes);
    assert_eq!(spans(&song.tracks[0]), [(0, 4, 60, 100), (4, 4, 62, 100), (8, 7, 64, 90), (15, 1, 64, 90)]);
    assert_eq!(song.tracks[0].end, 39);
    assert_eq!(song.tracks[0].loop_range, None);
    assert_eq!(song.tempo, [TempoPoint { tick: 0, bpm: 150.0 }]);
    assert!(project.warnings.is_empty(), "{:?}", project.warnings);
}

#[test]
fn every_parameter_command() {
    let bytes = [
        0xBA, 9, 0xBB, 60, 0xBC, 0xFE, 0xBD, 0, 0xBE, 90, 0xBF, 0, 0xC0, 127, 0xC1, 12, 0xC2, 30, 0xC3, 5,
        0xC4, 20, 0xC5, 1, 0xC8, 70, 0xCD, 8, 11, 9, 12, // the second reuses the command byte
        0xCC, 1, 2, 0xCD, 1, 1, 2, 3, 4, 0xB9, 0, 1, 2, 0x98, 0xBE, 10, 20, FINE,
    ];
    let (song, _) = track(&bytes);
    let lanes = &song.tracks[0].automation;
    let first = |param| lanes[&param][0].value;
    assert_eq!(song.tempo[0].bpm, 120.0);
    assert_eq!(first(Param::Priority), 9);
    assert_eq!(first(Param::KeyShift), -2);
    assert_eq!(first(Param::Pan), -64);
    assert_eq!(first(Param::PitchBend), 63);
    assert_eq!(first(Param::BendRange), 12);
    assert_eq!(first(Param::LfoSpeed), 30);
    assert_eq!(first(Param::LfoDelay), 5);
    assert_eq!(first(Param::ModDepth), 20);
    assert_eq!(first(Param::ModType), 1);
    assert_eq!(first(Param::Tune), 6);
    assert_eq!(first(Param::EchoVolume), 11);
    assert_eq!(first(Param::EchoLength), 12);
    // Two changes on one tick leave the last.
    assert_eq!(lanes[&Param::Volume], [Point { tick: 0, value: 90 }, Point { tick: 24, value: 20 }]);
    let raw: Vec<_> = song.tracks[0].raw.iter().map(|e| (e.label.as_str(), e.bytes.as_slice())).collect();
    assert_eq!(raw, [("PORT", &[1, 2][..]), ("XCMD", &[1, 1, 2, 3, 4]), ("MEMACC", &[0, 1, 2])]);
}

#[test]
fn patterns_repeats_and_loops_unfold() {
    let project = extract(song_rom(|rom| {
        let pattern = rom.add(&[0xD0, 40, 100, 0x86, 0xB4]);
        let start = rom.next();
        // VOICE; loop: PATT; repeated: note, REPT x3; GOTO loop
        let (looped, repeated) = (start + 4, start + 9);
        vec![rom.add(&with_pointers(
            &[&[0xBD, 0, 0x8C, 0x80, 0xB3], &[0xD0, 50, 100, 0x86, 0xB5, 3], &[0xB2], &[FINE]],
            &[pattern, repeated, looped],
        ))]
    }));
    let track = &project.songs[&SongId(0)].tracks[0];
    let starts: Vec<_> = track.notes.iter().map(|n| (n.start, n.key)).collect();
    assert_eq!(starts, [(12, 40), (18, 50), (24, 50), (30, 50)]);
    assert_eq!(track.loop_range, Some(LoopRange { start: 12, end: 36 }));
}

#[test]
fn ties_end_on_command_at_track_end_or_across_the_loop() {
    let (song, _) = track(&[0xBD, 0, 0xCF, 60, 100, 0xCF, 64, 0x98, 0xCE, 60, 0x8C, FINE]);
    assert_eq!(spans(&song.tracks[0]), [(0, 24, 60, 100), (0, 36, 64, 100)]);

    // Loop: wait 6, end tie, wait 18, start tie, wait 12, back to the start.
    let project = extract(song_rom(|rom| {
        let looped = rom.next() + 2;
        vec![rom.add(&with_pointers(
            &[&[0xBD, 0, 0x86, 0xCE, 60, 0x92, 0xCF, 60, 100, 0x8C, 0xB2], &[FINE]],
            &[looped],
        ))]
    }));
    let track = &project.songs[&SongId(0)].tracks[0];
    assert_eq!(track.loop_range, Some(LoopRange { start: 0, end: 36 }));
    assert_eq!(spans(track), [(24, 18, 60, 100)]);
}

#[test]
fn hostile_sequences_end_with_a_warning() {
    let warned = |data: Vec<u8>, text: &str| {
        let project = extract(data);
        assert!(project.warnings.iter().any(|w| w.contains(text)), "{text}: {:?}", project.warnings);
    };
    // A loop with no length, and a pattern that calls itself.
    warned(song_rom(|r| vec![r.add(&with_pointers(&[&[0xB2], &[]], &[r.next()]))]), "empty loop");
    warned(song_rom(|r| vec![r.add(&with_pointers(&[&[0xB3], &[]], &[r.next()]))]), "nested too deeply");
    // Two repeats that restart each other for ever.
    warned(
        song_rom(|r| {
            let start = r.next();
            vec![r.add(&with_pointers(&[&[0xBE, 1, 0xB5, 9], &[0xB5, 9], &[FINE]], &[start, start]))]
        }),
        "never ends",
    );
    // A loop to an address outside the ROM.
    warned(
        song_rom(|r| vec![r.add(&with_pointers(&[&[0x81, 0xB2], &[]], &[0x09FF_FFFF]))]),
        "outside the ROM",
    );
}

#[test]
fn corrupted_roms_never_panic() {
    let good = song_rom(|rom| {
        let start = rom.next();
        vec![rom.add(&with_pointers(&[&[0xBD, 0, 0xCF, 60, 100, 0x8C, 0xB2], &[FINE]], &[start]))]
    });
    let mut seed = 1u32;
    let mut random = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    for _ in 0..3000 {
        let mut bad = good.clone();
        for _ in 0..=random() % 6 {
            let at = 0x200 + random() as usize % (bad.len() - 0x200);
            bad[at] = random() as u8;
        }
        let rom = RomImage::from_bytes(bad).unwrap();
        if let Some((driver, candidate)) = detect(&rom) {
            let _ = driver.extract(&rom, &candidate, &mut |_| {});
        }
    }
}

#[test]
fn unsupported_files_are_explained() {
    let error = |bytes: &[u8]| RomImage::from_bytes(bytes.to_vec()).err().unwrap().to_string();
    assert!(error(b"").contains("not a recognised ROM"));
    assert!(error(b"PK\x03\x04....").contains("archive"));
    let empty = RomImage::from_bytes(TestRom::default().data).unwrap();
    assert!(detect(&empty).is_none());
}
