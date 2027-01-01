//! Checks exports of the user's own ROMs. Does nothing without them.

mod common;

use std::path::Path;

use cartwright_core::*;
use cartwright_exchange::{Style, midi};
use cartwright_formats::{RomImage, detect};
use common::*;

fn for_each_game(check: impl Fn(&Project) + Sync) {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../roms");
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    std::thread::scope(|scope| {
        for entry in entries.flatten() {
            let check = &check;
            scope.spawn(move || {
                let Ok(rom) = RomImage::open(&entry.path()) else { return };
                // The extractor's own tests check that supported games are recognised.
                let Some((driver, candidate)) = detect(&rom) else {
                    eprintln!("skipped: {} isn't supported", rom.title);
                    return;
                };
                check(&driver.extract(&rom, &candidate, &mut |_| {}).unwrap());
            });
        }
    });
}

#[test]
fn every_song_survives_midi() {
    for_each_game(|project| {
        for (id, song) in project.songs.iter().filter(|(_, song)| song.note_count() > 0) {
            let bytes = midi::export(project, song, Style::Exact).unwrap();
            let read = midi::import(&bytes, project, "x", song.bank, None).unwrap().song;
            let at = format!("{} song {}", project.name, id.0);
            assert_eq!(read.name, song.name, "{at}");
            assert_eq!(read.tracks.len(), song.tracks.len(), "{at}");
            for tick in song.tempo.iter().chain(&read.tempo).map(|t| t.tick) {
                assert!((read.tempo_at(tick) - song.tempo_at(tick)).abs() < 0.02, "{at} tempo at {tick}");
            }
            for (i, (before, after)) in song.tracks.iter().zip(&read.tracks).enumerate() {
                let (b, a) = (heard(before), heard(after));
                let differs = b.iter().zip(&a).find(|(b, a)| b != a);
                assert!(b == a, "{at} track {i}: {} and {} notes, {differs:?}", b.len(), a.len());
                assert_eq!(before.loop_range, after.loop_range, "{at} track {i}");
                for spec in &project.driver.params {
                    let lanes = [before, after].map(|t| t.automation.get(&spec.param));
                    for point in lanes.into_iter().flatten().flatten() {
                        let value = |t: &Track| t.value_at(spec.param, point.tick).unwrap_or(spec.default);
                        let place = format!("{at} track {i} {:?} at {}", spec.param, point.tick);
                        assert_eq!(value(before), value(after), "{place}");
                    }
                }
            }
        }
    });
}
