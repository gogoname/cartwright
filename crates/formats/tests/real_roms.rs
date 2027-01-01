//! Checks against the user's own ROMs in `roms/`. Each test passes without
//! checking anything if its game isn't there.

use std::path::Path;

use cartwright_core::*;
use cartwright_formats::{RomImage, detect};

/// Finds a game by its code, or by its title if it has no code.
fn extract(game: &str) -> Option<Project> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../roms");
    for entry in std::fs::read_dir(folder).ok()?.flatten() {
        let Ok(rom) = RomImage::open(&entry.path()) else { continue };
        if rom.game_code == game || rom.title == game {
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

#[test]
fn mario_kart_ds() {
    let Some(project) = extract("AMCE") else { return };
    // The game's 76 songs, then five groups of effects.
    assert_eq!(project.songs.range(..SongId(10_000)).count(), 76);
    assert_eq!(project.songs.len(), 76 + 1156);
    let music = project.songs.values().filter(|s| s.category == Category::Music).count();
    assert_eq!(music, 76);
    // The game itself asks for a few instruments that don't exist. All else is read.
    let unexpected = |w: &&String| !w.contains("doesn't exist") && !w.contains("one version of each");
    assert_eq!(project.warnings.iter().filter(unexpected).count(), 0, "{:?}", project.warnings);
}

#[test]
fn pokemon_platinum() {
    let Some(project) = extract("CPUE") else { return };
    // The ROM also has the previous game's archive, with 829.
    assert_eq!(project.songs.len(), 1013);
    let named = |name: &str| project.songs.values().find(|s| s.name == name).unwrap();
    let town = named("SEQ_TOWN04_D");
    assert_eq!((town.category, town.loops()), (Category::Music, true));
    assert_eq!(named("SEQ_PV001").category, Category::SoundEffect);
    let unexpected = |w: &&String| !w.contains("doesn't exist") && !w.contains("one version of each");
    assert_eq!(project.warnings.iter().filter(unexpected).count(), 0, "{:?}", project.warnings);
}

fn durations(project: &Project) -> Vec<(u32, u32)> {
    project.songs.iter().map(|(id, song)| (id.0, song.duration().round() as u32)).collect()
}

#[test]
fn a_link_to_the_past() {
    let Some(project) = extract("THE LEGEND OF ZELDA") else { return };
    assert_eq!(project.warnings, Vec::<String>::new());
    assert_eq!((project.songs.len(), project.instruments.len(), project.samples.len()), (33, 27, 23));
    assert_notes_resolve(&project);
    // The game's three sets of songs: for outdoors, dungeons and the ending.
    let first = |low: u32| durations(&project).into_iter().filter(|s| s.0 / 100 == low).count();
    assert_eq!([0, 1, 2].map(first), [15, 3, 15]);
}

#[test]
fn super_mario_world() {
    let Some(project) = extract("SUPER MARIOWORLD") else { return };
    assert_eq!(project.warnings, Vec::<String>::new());
    assert_eq!((project.songs.len(), project.instruments.len(), project.samples.len()), (40, 29, 19));
    assert_notes_resolve(&project);
}

#[test]
fn super_metroid() {
    let Some(project) = extract("Super Metroid") else { return };
    assert_eq!(project.warnings, Vec::<String>::new());
    assert_eq!((project.songs.len(), project.instruments.len(), project.samples.len()), (41, 183, 125));
    // Some songs use instruments of sets that other songs bring along.
    assert!(project.songs.values().all(|song| song.note_count() > 0));
    assert_notes_resolve(&project);
}

#[test]
fn earthbound() {
    let Some(project) = extract("EARTH BOUND") else { return };
    // Two instruments that are empty in the game too.
    assert_eq!(project.warnings.len(), 2, "{:?}", project.warnings);
    assert_eq!((project.songs.len(), project.instruments.len(), project.samples.len()), (186, 217, 197));
    assert!(project.songs.values().all(|song| song.note_count() > 0));
}

#[test]
fn donkey_kong_country() {
    let Some(project) = extract("DONKEY KONG COUNTRY") else { return };
    assert_eq!(project.warnings, Vec::<String>::new());
    // Songs give some of the samples more than one tuning.
    assert_eq!((project.songs.len(), project.instruments.len(), project.samples.len()), (27, 118, 69));
    assert!(project.songs.values().all(|song| song.note_count() > 0));
    assert_notes_resolve(&project);
}

#[test]
fn final_fantasy_iii() {
    let Some(project) = extract("FINAL FANTASY 3") else { return };
    assert_eq!(project.warnings, Vec::<String>::new());
    // 63 samples that songs load, 8 that are always there, and noises.
    assert_eq!((project.songs.len(), project.instruments.len(), project.samples.len()), (83, 82, 71));
    assert_notes_resolve(&project);
}
