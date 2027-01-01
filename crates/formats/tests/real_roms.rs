//! Checks against the user's own ROMs in `roms/`. Each test passes without
//! checking anything if its game isn't there.

use std::path::Path;

use cartwright_core::*;
use cartwright_formats::{RomImage, detect};

fn extract(game: &str) -> Option<Project> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../roms");
    for entry in std::fs::read_dir(folder).ok()?.flatten() {
        let Ok(rom) = RomImage::open(&entry.path()) else { continue };
        if rom.game_code == game {
            let (driver, candidate) = detect(&rom).expect("driver not detected");
            return Some(driver.extract(&rom, &candidate, &mut |_| {}).unwrap());
        }
    }
    eprintln!("skipped: no {game} ROM");
    None
}

/// Every note must find an instrument zone, unless the game itself plays it
/// before selecting an instrument.
fn assert_notes_resolve(project: &Project) {
    for (id, song) in &project.songs {
        for track in &song.tracks {
            for note in &track.notes {
                let current = track.programs.iter().rfind(|p| p.tick <= note.start);
                let Some(current) = current else { continue };
                let instrument = note.instrument.or(current.instrument).expect("missing instrument");
                assert!(
                    project.instruments[&instrument].zone(note.key, note.velocity).is_some(),
                    "song {}, {}: no zone for key {}",
                    id.0,
                    track.name,
                    note.key
                );
            }
        }
    }
}

/// Expected values come from the pret/pokeemerald decompilation.
#[test]
fn pokemon_emerald() {
    let Some(project) = extract("BPEE") else { return };
    assert_eq!(project.songs.len(), 610);
    assert_eq!(project.warnings, Vec::<String>::new());
    assert_eq!((project.driver.mix_rate, project.driver.max_sample_voices), (13379, 5));
    let song = |n: u32| &project.songs[&SongId(n)];
    // 1-269 are effects, 270-349 blank, 350-558 music, 559-609 voices.
    assert!((270..350).all(|n| song(n).tracks.is_empty()));
    assert!((350..=609).all(|n| song(n).note_count() > 0));
    let wrong =
        (1..=609).filter(|n| (song(*n).category == Category::Music) != (350..=558).contains(n)).count();
    assert!(wrong <= 2, "{wrong} songs in the wrong category");
    // Route 101
    assert_eq!((song(359).reverb, song(359).tracks.len(), song(359).loops()), (Some(50), 8, true));
    assert_notes_resolve(&project);
}

#[test]
fn zelda_minish_cap() {
    let Some(project) = extract("BZME") else { return };
    assert!(project.songs.len() > 500);
    assert_eq!(project.warnings, Vec::<String>::new());
    assert_notes_resolve(&project);
}
