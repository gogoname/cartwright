use cartwright_core::*;
use cartwright_formats::testrom::SnesCard;
use cartwright_formats::{RomImage, detect};

fn extract(data: Vec<u8>) -> Project {
    let rom = RomImage::from_bytes(data).unwrap();
    let (driver, candidate) = detect(&rom).expect("driver not detected");
    driver.extract(&rom, &candidate, &mut |_| {}).unwrap()
}

/// Instrument 0 is a looped sample, 1 is noise and 2 a click.
fn card(patterns: &[&[&[u8]]]) -> SnesCard {
    let patterns = patterns.iter().map(|voices| voices.iter().map(|v| v.to_vec()).collect()).collect();
    SnesCard {
        early: false,
        sets: vec![vec![patterns]],
        repeats: false,
        instruments: [[0, 0x8F, 0xE0, 0, 4, 0], [0x8C, 0xFF, 0xE0, 0, 1, 0], [1, 0xFF, 0xF2, 0x7F, 2, 0x80]]
            .concat(),
        drums: vec![],
        packed: false,
    }
}

fn song(patterns: &[&[&[u8]]]) -> Song {
    let project = extract(card(patterns).finish());
    assert!(project.warnings.is_empty(), "{:?}", project.warnings);
    project.songs[&SongId(1)].clone()
}

fn spans(track: &Track) -> Vec<(u32, u32, u8)> {
    track.notes.iter().map(|n| (n.start, n.length, n.key)).collect()
}

fn points(track: &Track, param: Param) -> Vec<(u32, i32)> {
    track.automation[&param].iter().map(|p| (p.tick, p.value)).collect()
}

#[test]
fn notes_leave_gaps_unless_tied() {
    let song = song(&[&[&[24, 0x7F, 0xA4, 0xC8, 0xC9, 12, 0x2F, 0xA5, 24, 0x7F, 0xA6, 0xA7, 0]]]);
    // 48 and 24 ticks with a gap of two, then half of 12.
    assert_eq!(spans(&song.tracks[0]), [(0, 46, 60), (72, 5, 61), (84, 22, 62), (108, 22, 63)]);
    assert!(song.tracks[0].notes.iter().all(|n| n.velocity == 126));
    assert_eq!((song.end(), song.loops(), song.tracks.len()), (132, false, 1));
}

#[test]
fn patterns_calls_and_transposing() {
    // The called part is at the start of the next voice's data.
    let called = SnesCard::SONGS + 2 + 4 + 16 + 11;
    let [low, high] = called.to_le_bytes();
    let voice: &[u8] = &[0xE9, 2, 0xEA, 0xFF, 12, 0x7F, 0xEF, low, high, 2, 0];
    let song = song(&[&[voice, &[12, 0x7F, 0xA4, 0]]]);
    // The pattern ends with the first voice to finish, which is the second one.
    assert_eq!(spans(&song.tracks[0]), [(0, 10, 61), (12, 1, 61)]);
    assert_eq!(spans(&song.tracks[1]), [(0, 10, 62)]);
}

#[test]
fn songs_repeat_from_where_the_list_goes_back() {
    let mut card = card(&[&[&[24, 0x7F, 0xA4, 0]], &[&[24, 0x7F, 0xA6, 0]]]);
    card.repeats = true;
    let song = &extract(card.finish()).songs[&SongId(1)];
    assert_eq!(song.tracks[0].loop_range, Some(LoopRange { start: 0, end: 48 }));
    assert_eq!(spans(&song.tracks[0]), [(0, 22, 60), (24, 22, 62)]);

    // Here the key goes on rising, so there is no true repeat.
    card.sets[0][0][1][0] = vec![24, 0x7F, 0xA6, 0xE9, 1, 0];
    let song = &extract(card.finish()).songs[&SongId(1)];
    // The first time differs from all others.
    assert_eq!(song.tracks[0].loop_range, Some(LoopRange { start: 48, end: 96 }));
    assert_eq!(spans(&song.tracks[0]), [(0, 22, 60), (24, 22, 62), (48, 22, 61), (72, 22, 63)]);
}

#[test]
fn fades_are_written_step_by_step() {
    let voice: &[u8] = &[
        0xE7, 32, 0xE8, 2, 36, 0xED, 100, 0xEE, 4, 200, 0xE1, 0x80, 0xE2, 2, 20, 0xE5, 90, 0xF4, 30, 0xE3, 1,
        2, 3, 24, 0x7F, 0xA4, 0xF9, 2, 2, 0xA6, 0,
    ];
    let song = song(&[&[voice]]);
    let track = &song.tracks[0];
    use Param::*;
    assert_eq!(points(track, Volume), [(0, 125), (1, 150), (2, 175), (3, 200)]);
    // From the right to the left, upside down on the left.
    assert_eq!(points(track, Pan), [(0, 0), (1, -64)]);
    assert_eq!(points(track, Surround), [(0, 1)]);
    // Up two semitones after two ticks, in two steps.
    assert_eq!(points(track, PitchBend), [(0, 0), (2, 0), (3, 256), (4, 512)]);
    for (param, value) in [(MasterVolume, 90), (Tune, 30), (LfoDelay, 1), (LfoSpeed, 2), (ModDepth, 3)] {
        assert_eq!(points(track, param), [(0, value)], "{param:?}");
    }
    let tempo: Vec<_> =
        song.tempo.iter().map(|t| (t.tick, (t.bpm * 24.0 * 256.0 / 30_000.0).round())).collect();
    assert_eq!(tempo, [(0, 34.0), (1, 36.0)]);
}

#[test]
fn far_slides_get_a_wider_range() {
    let song = song(&[&[&[48, 0x7F, 0x80, 0xF9, 0, 2, 0xA8, 0xA4, 0]]]);
    let track = &song.tracks[0];
    assert_eq!(points(track, Param::BendRange), [(0, 64), (48, 32)]);
    // 40 semitones up, in steps of half the usual size.
    assert_eq!(points(track, Param::PitchBend), [(0, 0), (1, 20 * 128), (2, 40 * 128), (48, 0)]);
}

#[test]
fn echo_is_for_the_whole_song() {
    let voice: &[u8] = &[0xF5, 2, 40, 0xD8, 0xF7, 3, 0xF0, 1, 24, 0x7F, 0xA4, 0xF6, 0xA4, 0];
    let song = song(&[&[voice, &[48, 0x7F, 0xA4, 0]]]);
    use Param::*;
    let sends = [0, 1].map(|i| points(&song.tracks[i], EchoSend)[0].1);
    assert_eq!(sends, [0, 1]);
    assert_eq!(points(&song.tracks[0], EchoLeft), [(0, 40), (24, 0)]);
    assert_eq!(points(&song.tracks[0], EchoRight), [(0, -40), (24, 0)]);
    let settings = [EchoDelay, EchoFeedback, EchoFilter].map(|p| points(&song.tracks[0], p)[0].1);
    assert_eq!(settings, [3, -16, 1]);
}

#[test]
fn instruments_and_drums() {
    let voice: &[u8] = &[24, 0x7F, 0xA4, 0xE0, 2, 0xA4, 0xE0, 1, 0xA4, 0xFA, 1, 0xCA, 0xCB, 0];
    let project = extract(card(&[&[voice]]).finish());
    let song = &project.songs[&SongId(1)];
    let zones = |i: usize| {
        let note = &song.tracks[0].notes[i];
        let id = song.tracks[0].instrument_of(note).unwrap();
        project.instruments[&id].zone(note.key, note.velocity).unwrap()
    };
    let Source::Sample { sample, .. } = zones(0).source else { panic!() };
    let sample = &project.samples[&sample];
    // Both blocks go into the loop, once as they first sound and then as they repeat.
    assert_eq!((sample.loop_start, sample.pcm.len()), (Some(16), 32));
    assert!(sample.pcm[0] > 10_000 && sample.pcm[8] < -10_000);
    // 535 / 4096 of the chip's rate, times the tuning of 4.
    assert!((zones(0).rate.unwrap() - 32_000.0 * 535.0 * 4.0 / 4096.0).abs() < 0.01);
    assert_eq!(zones(0).envelope, Envelope::Snes { adsr1: 0x8F, adsr2: 0xE0, gain: 0 });
    let Source::Sample { sample, .. } = zones(1).source else { panic!() };
    assert_eq!(project.samples[&sample].loop_start, None);
    assert_eq!(zones(2).source, Source::Hiss { speed: 0x0C });
    // Drums count from instrument 1, on keys from 36.
    assert_eq!((song.tracks[0].notes[3].key, song.tracks[0].notes[4].key), (36, 37));
    assert_eq!((&zones(3).source, zones(3).fixed_key), (&zones(2).source, Some(60)));
    assert_eq!((&zones(4).source, zones(4).fixed_key), (&zones(1).source, Some(60)));
}

#[test]
fn every_set_of_songs_is_found() {
    let mut card = card(&[&[&[24, 0x7F, 0xA4, 0]]]);
    card.sets.push(vec![vec![vec![vec![24, 0x7F, 0xA5, 0]]], vec![vec![vec![24, 0x7F, 0xA4, 0]]]]);
    let project = extract(card.finish());
    let found: Vec<_> = project.songs.iter().map(|(id, s)| (id.0, s.tracks[0].notes[0].key)).collect();
    // The second song of the other set is the same as the first, so it's left out.
    assert_eq!(found, [(1, 60), (101, 61)]);
    assert_eq!((project.banks.len(), project.instruments.len(), project.samples.len()), (2, 3, 2));
}

#[test]
fn songs_can_come_in_packs() {
    let note = |key: u8| vec![vec![vec![24, 0x7F, key, 0]]];
    let mut card = card(&[&[&[24, 0x7F, 0xA4, 0]]]);
    card.packed = true;
    // The second pack has a list of two songs, and the game plays the second.
    card.sets.push(vec![note(0xA5), note(0xA6)]);
    let project = extract(card.finish());
    let keys: Vec<_> = project.songs.iter().map(|(id, s)| (id.0, s.tracks[0].notes[0].key)).collect();
    assert_eq!(keys, [(1, 60), (2, 62)]);
    assert_eq!(project.banks.len(), 1);
}

#[test]
fn slides_can_wrap_around() {
    // From the lowest key down by one: the driver sees 127 instead.
    let song = song(&[&[&[0xF1, 0, 4, 0xFF, 24, 0x7F, 0x80, 0]]]);
    let last = points(&song.tracks[0], Param::PitchBend).last().copied();
    assert_eq!(points(&song.tracks[0], Param::BendRange).last(), Some(&(0, 127)));
    assert_eq!(last, Some((4, 32 * 256 - 1)));
}

#[test]
fn ties_stall_the_vibrato() {
    let song = song(&[&[&[0xE3, 0, 20, 90, 24, 0x7F, 0xA4, 0xC8, 0xC8, 0xC9, 0xC9, 0]]]);
    assert_eq!(points(&song.tracks[0], Param::Stall), [(24, 1), (48, 1), (72, 1)]);
}

#[test]
fn the_first_version_has_other_numbers() {
    let voice: &[u8] = &[
        0xE2, 31, 0xE7, 100, 0xDB, 0x45, 24, 0x7F, 0xA4, 0xC6, 0xC7, 0xD1, 0xDA, 2, 0xA4, 0xDD, 0, 1, 0xA5, 0,
    ];
    let mut card = card(&[&[voice]]);
    card.early = true;
    card.instruments = [[0, 0x8F, 0xE0, 0, 4], [0x8C, 0xFF, 0xE0, 0, 1], [1, 0xFF, 0xF2, 0x7F, 2]].concat();
    card.drums = [[0, 0xFF, 0xE0, 0, 4, 0xA4], [1, 0xFF, 0xE0, 0, 4, 0xA8]].concat();
    let project = extract(card.finish());
    let song = &project.songs[&SongId(1)];
    let track = &song.tracks[0];
    assert_eq!(spans(track), [(0, 46, 60), (72, 22, 37), (96, 22, 60)]);
    assert_eq!(points(track, Param::Volume), [(0, 100)]);
    // Only the two highest bits turn the wave upside down.
    assert_eq!((points(track, Param::Pan), points(track, Param::Surround)), (vec![(0, 32)], vec![(0, 2)]));
    assert_eq!(points(track, Param::PitchBend).last(), Some(&(97, 256)));
    // Always one faster than asked.
    assert!((song.tempo[0].bpm - 32.0 * 30_000.0 / 256.0 / 24.0).abs() < 1e-9);
    let drum = project.instruments[&track.instrument_of(&track.notes[1]).unwrap()].zone(37, 100).unwrap();
    assert_eq!(drum.fixed_key, Some(64));
}

#[test]
fn copier_headers_are_ignored() {
    let plain = card(&[&[&[24, 0x7F, 0xA4, 0]]]).finish();
    let mut copied = vec![0; 512];
    copied.extend(&plain);
    let [a, b] = [plain, copied].map(|data| RomImage::from_bytes(data).unwrap());
    assert_eq!((a.title.as_str(), &a.data), ("TEST CARD", &b.data));
}

#[test]
fn songs_that_never_end_are_cut_short() {
    // A call to itself, and a pattern with nothing but settings.
    let at = (SnesCard::SONGS + 2 + 4 + 16).to_le_bytes();
    for voice in [vec![0xEF, at[0], at[1], 9, 0], vec![0xED, 9, 0]] {
        let mut card = card(&[&[&voice]]);
        card.repeats = true;
        extract(card.finish());
    }
}

/// Changes a few random bytes many times over.
fn damage(early: bool) {
    let voice: &[u8] = &[
        0xE0, 1, 0xF5, 2, 40, 0xD8, 0xF7, 3, 0xF0, 1, 0xE2, 2, 20, 0xEE, 4, 200, 0xF1, 1, 2, 3, 12, 0x7F,
        0xA4, 0xF9, 2, 2, 0xA6, 0xC8, 0xCA, 0,
    ];
    let mut card = card(&[&[voice, voice], &[voice]]);
    card.early = early;
    card.repeats = true;
    let good = card.finish();
    extract(good.clone());
    let used = good.iter().rposition(|b| *b != 0).unwrap();
    let run = &|seed: u32| {
        let mut state = seed;
        let mut random = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as usize
        };
        for _ in 0..400 {
            let mut bad = good.clone();
            for _ in 0..1 + random() % 6 {
                // Mostly in the sound data.
                let at =
                    if random() % 8 == 0 { random() % 0x8000 } else { 0x8000 + random() % (used - 0x8000) };
                bad[at] = if random() % 3 == 0 { 0xFF } else { random() as u8 };
            }
            if random() % 8 == 0 {
                bad.truncate(0x8000 + random() % (used - 0x8000));
            }
            let Ok(rom) = RomImage::from_bytes(bad) else { continue };
            if let Some((driver, candidate)) = detect(&rom) {
                let _ = driver.extract(&rom, &candidate, &mut |_| {});
            }
        }
    };
    std::thread::scope(|scope| (1..=4).for_each(|seed| drop(scope.spawn(move || run(seed * 7919)))));
}

#[test]
fn damage_never_crashes() {
    damage(false);
}

#[test]
fn damage_never_crashes_the_first_version() {
    damage(true);
}
