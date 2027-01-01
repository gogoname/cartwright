//! Plays parts of songs in the user's own ROMs. Does nothing without them.

use std::path::Path;
use std::sync::Arc;

use cartwright_core::Category;
use cartwright_engine::{Mode, Sequence, SoundBank, Synth};
use cartwright_formats::{RomImage, System, detect};

/// Consoles whose songs can be played.
const PLAYED: [System; 2] = [System::Gba, System::Nds];

#[test]
fn every_song_makes_sound() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../roms");
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    std::thread::scope(|scope| {
        for entry in entries.flatten() {
            scope.spawn(move || {
                let Ok(rom) = RomImage::open(&entry.path()) else { return };
                if !PLAYED.contains(&rom.system) {
                    return;
                }
                // The extractor's own tests check that supported games are recognised.
                let Some((driver, candidate)) = detect(&rom) else {
                    eprintln!("skipped: {} isn't supported", rom.title);
                    return;
                };
                let project = driver.extract(&rom, &candidate, &mut |_| {}).unwrap();
                let bank = Arc::new(SoundBank::new(&project));
                let mut audio = vec![[0.0f32; 2]; 48_000 * 2];
                for (id, song) in project.songs.iter().filter(|(_, s)| s.category == Category::Music) {
                    for mode in [Mode::Faithful, Mode::Clean] {
                        let sequence = Arc::new(Sequence::new(&project, song, &bank));
                        let mut synth = Synth::new(&project.driver, bank.clone(), sequence, 48_000, mode);
                        let mut peak = 0.0f32;
                        // A few songs begin with silence.
                        for _ in 0..3 {
                            synth.render(&mut audio);
                            assert!(audio.iter().flatten().all(|s| s.is_finite()));
                            peak = audio.iter().flatten().fold(peak, |peak, s| peak.max(s.abs()));
                            if peak > 0.005 {
                                break;
                            }
                        }
                        assert!(peak > 0.005, "{} song {} is silent in {mode:?} mode", project.name, id.0);
                    }
                }
            });
        }
    });
}

#[test]
fn live_edits_never_disturb_a_song() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../roms");
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    std::thread::scope(|scope| {
        for entry in entries.flatten() {
            scope.spawn(move || {
                let Ok(rom) = RomImage::open(&entry.path()) else { return };
                if !PLAYED.contains(&rom.system) {
                    return;
                }
                // The extractor's own tests check that supported games are recognised.
                let Some((driver, candidate)) = detect(&rom) else {
                    eprintln!("skipped: {} isn't supported", rom.title);
                    return;
                };
                let project = driver.extract(&rom, &candidate, &mut |_| {}).unwrap();
                let bank = Arc::new(SoundBank::new(&project));
                let music = project.songs.iter().filter(|(_, s)| s.category == Category::Music && s.loops());
                for (id, song) in music.step_by(6) {
                    let sequence = Arc::new(Sequence::new(&project, song, &bank));
                    let start = u64::from(song.end()).saturating_sub(150);
                    let mut synths = [0, 1].map(|_| {
                        let mode = Mode::Faithful;
                        let mut synth =
                            Synth::new(&project.driver, bank.clone(), sequence.clone(), 48_000, mode);
                        synth.skip_to(start);
                        synth
                    });
                    // Across the loop point, where settings carry over from the end.
                    let mut audio = [0, 1].map(|_| vec![[0.0f32; 2]; 4800]);
                    for _ in 0..60 {
                        synths[1].replace_sequence(sequence.clone());
                        synths[0].render(&mut audio[0]);
                        synths[1].render(&mut audio[1]);
                        assert!(audio[0] == audio[1], "{} song {} changed", project.name, id.0);
                    }
                }
            });
        }
    });
}
