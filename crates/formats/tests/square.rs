use cartwright_core::*;
use cartwright_formats::testrom::SquareCard;
use cartwright_formats::{RomImage, detect};

const BASE: u16 = 0x3000;

fn extract(voices: &[&[u8]], base: u16) -> Project {
    let songs = vec![voices.iter().map(|v| v.to_vec()).collect()];
    let rom = RomImage::from_bytes(SquareCard { songs, base }.finish()).unwrap();
    let (driver, candidate) = detect(&rom).expect("driver not detected");
    assert_eq!(driver.id(), "square");
    driver.extract(&rom, &candidate, &mut |_| {}).unwrap()
}

fn song(voices: &[&[u8]]) -> Song {
    let project = extract(voices, BASE);
    assert!(project.warnings.is_empty(), "{:?}", project.warnings);
    project.songs[&SongId(0)].clone()
}

fn spans(track: &Track) -> Vec<(u32, u32, u8)> {
    track.notes.iter().map(|n| (n.start, n.length, n.key)).collect()
}

fn points(track: &Track, param: Param) -> Vec<(u32, i32)> {
    track.automation[&param].iter().map(|p| (p.tick, p.value)).collect()
}

/// A note, by its semitone and length. 12 is a tie and 13 a rest.
const fn note(semitone: u8, ticks: u8) -> u8 {
    let mut length = 0;
    while SquareCard::LENGTHS[length as usize] != ticks {
        length += 1;
    }
    semitone * 14 + length
}

const TIE: u8 = note(12, 24);
const REST: u8 = note(13, 24);
const C: u8 = note(0, 24);
const D: u8 = note(2, 24);
const E: u8 = note(4, 24);

#[test]
fn notes_leave_gaps_unless_tied_or_joined() {
    // The last has a length of its own, and an octave and transposing.
    let voice =
        [0xD6, 5, C, TIE, REST, 0xE4, D, E, 0xE5, C, 0xE6, C, D, 0xE7, 0xD7, 0xD9, 1, 0xE8, 7, E, 0xEB];
    let song = song(&[&voice]);
    let track = &song.tracks[0];
    let expected =
        [(0, 46, 60), (72, 24, 62), (96, 22, 64), (120, 22, 60), (144, 24, 60), (168, 22, 62), (192, 5, 77)];
    assert_eq!(spans(track), expected);
    assert_eq!(points(track, Param::Legato), [(96, 1), (120, 0)]);
    assert_eq!((song.end(), song.loops(), song.tracks.len()), (199, false, 1));
}

#[test]
fn repeats_can_end_early() {
    // C D, C E: the second time leaves for the E.
    let exit = (BASE + 11).to_le_bytes();
    let voice = [0xD6, 5, 0xE2, 1, C, 0xF5, 2, exit[0], exit[1], D, 0xE3, E, 0xEB];
    let song = song(&[&voice]);
    assert_eq!(spans(&song.tracks[0]).iter().map(|n| n.2).collect::<Vec<_>>(), [60, 62, 60, 64]);
}

#[test]
fn loops_start_where_they_sound_the_same() {
    // The volume and octave at the jump aren't those of the first time.
    let [low, high] = (BASE + 4).to_le_bytes();
    let song = song(&[&[0xD6, 5, 0xC4, 90, C, D, 0xC4, 60, 0xF6, low, high]]);
    let track = &song.tracks[0];
    assert_eq!(track.loop_range, Some(LoopRange { start: 48, end: 96 }));
    assert_eq!(points(track, Param::Volume), [(0, 90), (48, 60)]);
    assert_eq!(track.notes.len(), 4);
}

#[test]
fn settings_slide() {
    let voices: [&[u8]; 2] = [
        &[0xF0, 120, 0xD6, 5, 0xC4, 20, 0xC5, 4, 40, 0xC6, 0, 0xC8, 3, 12, C, TIE, 0xF1, 2, 60, C, 0xEB],
        &[0xF2, 0x80, 0xF7, 2, 20, 0xC9, 3, 16, 0xCF, C, 0xCA, C, 0xEB],
    ];
    let song = song(&voices);
    let track = &song.tracks[0];
    // They move on the tick that sets them too.
    assert_eq!(points(track, Param::Volume), [(0, 25), (1, 30), (2, 35), (3, 40)]);
    assert_eq!(points(track, Param::Pan), [(0, -64)]);
    let bends = points(track, Param::PitchBend);
    // An octave up in four equal steps of the chip's pitch, until the next note.
    assert_eq!(bends.iter().map(|b| b.0).collect::<Vec<_>>(), [0, 1, 2, 3, 48]);
    assert_eq!((bends[3].1, bends[4].1), (12 * 256, 0));
    let tempo: Vec<_> = song.tempo.iter().map(|t| (t.tick, t.bpm.round())).collect();
    assert_eq!(tempo, [(0, 120.0), (48, 90.0), (49, 60.0)]);

    let other = &song.tracks[1];
    assert_eq!(points(other, Param::EchoLeft), [(0, -64)]);
    assert_eq!(points(other, Param::EchoFeedback), [(0, 10), (1, 20)]);
    assert_eq!(points(other, Param::ModDepth), [(0, 16), (24, 0)]);
    assert_eq!(points(other, Param::LfoSpeed), [(0, 16)]);
}

#[test]
fn slides_can_go_far() {
    // Four octaves up, then an ordinary note.
    let song = song(&[&[0xD6, 3, 0xC8, 7, 48, C, C, 0xEB]]);
    let track = &song.tracks[0];
    assert_eq!(points(track, Param::BendRange), [(0, 127), (24, 32)]);
    let semitones = track.value_at(Param::PitchBend, 20).unwrap() * 127 / 32;
    assert!((semitones - 48 * 256).abs() < 8, "{semitones}");
}

#[test]
fn instruments_come_from_the_song_the_driver_and_noise() {
    let voice = [0xD6, 5, 0xDC, 0x20, 0xDD, 3, C, 0xDC, 0, C, 0xDC, 0x20, 0xCF, 9, 0xD0, C, 0xEB];
    let project = extract(&[&voice], BASE);
    let track = &project.songs[&SongId(0)].tracks[0];
    let zones: Vec<&Zone> = (track.programs.iter())
        .map(|p| &project.instruments[&p.instrument.expect("no such instrument")].zones[0])
        .collect();
    let sample = |zone: &Zone| match zone.source {
        Source::Sample { sample, .. } => project.samples[&sample].pcm.len(),
        _ => 0,
    };
    assert_eq!(zones.len(), 3);
    // Looped samples keep a second time round, which can differ from the first.
    assert_eq!((sample(zones[0]), sample(zones[1])), (32, 16));
    assert_ne!(zones[0].source, zones[1].source);
    assert_eq!(zones[2].source, Source::Hiss { speed: 9 });
    assert_eq!(points(track, Param::Attack), [(0, 3), (24, -1)]);
}

#[test]
fn addresses_may_start_over_from_zero() {
    let base = 0xFFFE;
    let [low, high] = 0u16.to_le_bytes();
    let project = extract(&[&[0xD6, 5, C, D, 0xF6, low, high]], base);
    assert!(project.songs[&SongId(0)].loops());
}

#[test]
fn damaged_songs_do_no_harm() {
    // Any commands with any arguments, without an end.
    let mut seed = 1u32;
    for _ in 0..40 {
        let mut voice: Vec<u8> = vec![C];
        voice.extend((0..300).map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let byte = (seed >> 24) as u8;
            if matches!(byte, 0xEB..0xF0 | 0xFD..) { C } else { byte }
        }));
        extract(&[&voice, &voice[7..]], BASE);
    }
    // Repeats forever without playing anything.
    let [low, high] = (BASE + 1).to_le_bytes();
    extract(&[&[C, 0xF6, low, high], &[C, 0xE2, 0, 0xE3]], BASE);
}
