use std::collections::BTreeMap;

use cartwright_core::*;

fn note(start: u32, length: u32, key: u8) -> Note {
    Note { start, length, key, velocity: 100, instrument: None }
}

fn project() -> Project {
    let driver = DriverProfile {
        id: "x".into(),
        name: "X".into(),
        ticks_per_quarter: 24,
        max_tracks: 2,
        max_sample_voices: 1,
        max_pulse_voices: 0,
        max_noise_voices: 1,
        mix_rate: 13379,
        frame_rate: 60.0,
        master_volume: 1.0,
        default_reverb: 0,
        snes: None,
        params: Vec::new(),
    };
    let zone = |source| Zone {
        key_low: 0,
        key_high: 127,
        velocity_low: 0,
        velocity_high: 127,
        fixed_key: None,
        root_key: None,
        rate: None,
        pan: None,
        source,
        envelope: Envelope::Psg { attack: 0, decay: 0, sustain: 15, release: 0 },
        hardware_length: 0,
    };
    let instrument = |source| Instrument { name: "I".into(), zones: vec![zone(source)], origin: None };
    let mut song = Song::blank("S".into(), &driver, Some(InstrumentId(0)));
    song.tracks[0].add_notes(vec![note(0, 24, 60), note(24, 24, 64), note(48, 24, 67)]);
    Project {
        name: "P".into(),
        source: None,
        driver,
        songs: BTreeMap::from([(SongId(3), song)]),
        instruments: BTreeMap::from([
            (InstrumentId(0), instrument(Source::Noise { short: false })),
            (InstrumentId(1), instrument(Source::Wave { steps: [0; 16] })),
        ]),
        banks: BTreeMap::new(),
        samples: BTreeMap::new(),
        warnings: Vec::new(),
    }
}

const ID: SongId = SongId(3);

fn starts(track: &Track) -> Vec<(u32, u8)> {
    track.notes.iter().map(|n| (n.start, n.key)).collect()
}

#[test]
fn selection_follows_moved_notes() {
    let mut track = project().songs[&ID].tracks[0].clone();
    let selection = track.move_notes(&Selection::from([0]), 60, 1);
    assert_eq!(starts(&track), [(24, 64), (48, 67), (60, 61)]);
    assert_eq!(selection, Selection::from([2]));
    // The group stops at the edges without changing shape.
    track.move_notes(&Selection::from([0, 1, 2]), -1000, 1000);
    assert_eq!(starts(&track), [(0, 124), (24, 127), (36, 121)]);
}

#[test]
fn resize_quantise_velocity_and_remove() {
    let mut track = project().songs[&ID].tracks[0].clone();
    track.resize_notes(&Selection::from([0, 1]), -100);
    assert_eq!(track.notes.iter().map(|n| n.length).collect::<Vec<_>>(), [1, 1, 24]);
    let selection = track.move_notes(&Selection::from([1]), 4, 0);
    track.quantise(&selection, 6);
    assert_eq!(starts(&track)[1].0, 30);
    track.set_velocities(&BTreeMap::from([(0, 0), (2, 50), (99, 1)]));
    assert_eq!(track.notes.iter().map(|n| n.velocity).collect::<Vec<_>>(), [1, 100, 50]);
    track.remove_notes(&Selection::from([0, 2]));
    assert_eq!(starts(&track), [(30, 64)]);
}

#[test]
fn copied_notes_survive_the_clipboard() {
    let track = &project().songs[&ID].tracks[0];
    let copied = track.copy_notes(&Selection::from([1, 2]));
    assert_eq!(copied, [note(0, 24, 64), note(24, 24, 67)]);
    assert_eq!(notes_from_text(&notes_to_text(copied.clone(), 24), 24), Some(copied.clone()));
    assert_eq!(notes_from_text("hello", 24), None);
    // A game that counts twice as finely gets the same rhythm.
    let finer = notes_from_text(&notes_to_text(copied, 24), 48);
    assert_eq!(finer, Some(vec![note(0, 48, 64), note(48, 48, 67)]));
    assert_eq!(notes_from_text(&notes_to_text(vec![note(0, 0, 200)], 24), 24), None);
}

#[test]
fn drawing_over_points_replaces_them() {
    let mut track = Track::default();
    track.write_points(Param::Pan, &BTreeMap::from([(0, 1), (10, 2), (20, 3), (30, 4)]));
    track.write_points(Param::Pan, &BTreeMap::from([(5, 9), (20, 8)]));
    let lane: Vec<_> = track.automation[&Param::Pan].iter().map(|p| (p.tick, p.value)).collect();
    assert_eq!(lane, [(0, 1), (5, 9), (20, 8), (30, 4)]);
    assert_eq!(track.value_at(Param::Pan, 19), Some(9));
}

#[test]
fn instruments_change_whole_track_or_from_a_point() {
    let mut track = project().songs[&ID].tracks[0].clone();
    track.set_instrument(InstrumentId(1), 5, Some(24));
    assert_eq!([0, 24].map(|t| track.instrument_at(t)), [Some(InstrumentId(0)), Some(InstrumentId(1))]);
    track.notes[0].instrument = Some(InstrumentId(1));
    track.set_instrument(InstrumentId(0), 0, None);
    assert_eq!((track.programs.len(), track.notes[0].instrument), (1, None));
}

#[test]
fn length_and_loops() {
    let mut song = project().songs[&ID].clone();
    song.set_length(96);
    assert_eq!(song.common_loop(), Some(Some(LoopRange { start: 0, end: 96 })));
    song.set_loop(Some(500));
    assert_eq!(song.common_loop(), Some(Some(LoopRange { start: 95, end: 96 })));
    song.set_loop(None);
    // Without a loop, a late note makes the track longer.
    song.tracks[0].add_notes(vec![note(200, 10, 60)]);
    assert_eq!(song.end(), 210);
}

#[test]
fn undo_and_redo_restore_exactly() {
    let mut project = project();
    let original = project.clone();
    let mut history = History::default();
    history.edit_song(&mut project, ID, "Move", |s| s.tracks[0].move_notes(&Selection::from([0]), 7, 0));
    history.seal();
    let new = history.add_song(&mut project, original.songs[&ID].clone());
    assert_eq!(new, SongId(4));
    history.rename_instrument(&mut project, InstrumentId(1), "Flute");
    history.delete_song(&mut project, ID);
    let edited = project.clone();
    while history.undo(&mut project).is_some() {}
    assert_eq!(project, original);
    assert!(!history.is_modified());
    while history.redo(&mut project).is_some() {}
    assert_eq!(project, edited);
}

#[test]
fn continuous_edits_undo_together() {
    let mut project = project();
    let mut history = History::default();
    let mut rename = |history: &mut History, name: &str| {
        history.edit_song(&mut project, ID, "Rename", |s| s.name = name.into()).unwrap().1
    };
    for name in ["A", "AB", "ABC"] {
        rename(&mut history, name);
    }
    history.seal();
    rename(&mut history, "D");
    assert!(!rename(&mut history, "D"), "no change is no edit");
    history.undo(&mut project);
    assert_eq!(project.songs[&ID].name, "ABC");
    history.undo(&mut project);
    assert_eq!((project.songs[&ID].name.as_str(), history.undo_label()), ("S", None));
}

#[test]
fn modified_tracks_the_saved_state() {
    let mut project = project();
    let mut history = History::default();
    let mut rename = |history: &mut History, name: &str| {
        history.seal();
        history.edit_song(&mut project, ID, "Rename", |s| s.name = name.into());
    };
    rename(&mut history, "A");
    history.mark_saved();
    assert!(!history.is_modified());
    rename(&mut history, "B");
    assert!(history.is_modified());
    history.undo(&mut project);
    assert!(!history.is_modified(), "undoing back to the saved state");
    history.undo(&mut project);
    assert!(history.is_modified());
}

#[test]
fn console_limits_are_reported() {
    let mut project = project();
    assert!(project.console_limits(&project.songs[&ID]).is_empty(), "touching notes don't overlap");
    let song = project.songs.get_mut(&ID).unwrap();
    song.tracks[0].add_notes(vec![note(10, 5, 72)]);
    song.add_track(None, 0, 100);
    song.add_track(None, 0, 100);
    let limits = project.console_limits(&project.songs[&ID]);
    assert_eq!(limits, ["3 tracks; the console plays 2", "2 noise notes at once; the console plays 1"]);
}
