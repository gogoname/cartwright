//! Checks exports of the user's own ROMs. Does nothing without them.

mod common;

use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use cartwright_core::*;
use cartwright_exchange::{Style, midi, sf2};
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
                        // MIDI has no room for pans that overshoot either side.
                        let overshoots = spec.param == Param::Pan && spec.max < 100;
                        let kept = |v: i32| if overshoots { v.clamp(-64, 63) } else { v };
                        assert_eq!(kept(value(before)), value(after), "{place}");
                    }
                }
            }
        }
    });
}

/// What SNES songs can set that SF2 and MIDI have no place for.
const SNES_ONLY: [Param; 10] = [
    Param::EchoLeft,
    Param::EchoRight,
    Param::Attack,
    Param::Decay,
    Param::Sustain,
    Param::Release,
    Param::TremoloDepth,
    Param::Surround,
    Param::PitchModulation,
    Param::Stall,
];

#[test]
fn other_software_plays_the_same_music() {
    for_each_game(|project| {
        let font = sf2::export(project, &project.instruments.keys().copied().collect()).unwrap();
        println!("{}: SF2 of {} KB", project.name, font.len() / 1024);
        let music = |song: &Song| {
            song.category == Category::Music && song.note_count() > 50 && song.duration() > 15.0
        };
        let songs: Vec<_> = project.songs.iter().filter(|(_, s)| music(s)).step_by(6).collect();
        let (next, poor) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
        let work = || {
            while let Some((id, song)) = songs.get(next.fetch_add(1, Relaxed)) {
                let mut song = (*song).clone();
                if project.driver.snes.is_some() {
                    let plain = |track: &mut Track| track.automation.retain(|p, _| !SNES_ONLY.contains(p));
                    song.tracks.iter_mut().for_each(plain);
                }
                // The console's clock runs a little slower than the tempo says.
                let mut slowed = song.clone();
                slowed
                    .tempo
                    .iter_mut()
                    .for_each(|t| t.bpm *= project.driver.frame_rate / project.driver.frame_rate.round());
                let midi = midi::export(project, &slowed, Style::Standard).unwrap();
                let seconds = song.duration().min(20.0);
                let (here, there) =
                    (play_here(project, &song, seconds), play_elsewhere(&font, &midi, seconds));
                let pitch = likeness(&semitones(&here), &semitones(&there));
                let curve = |audio: &[[f32; 2]]| audio.chunks(11_025).map(loudness).collect::<Vec<_>>();
                let volume = likeness(&curve(&here), &curve(&there));
                println!("{} {:>4} pitch {pitch:.3} volume {volume:.3}", project.name, id.0);
                // The first is mostly one rough tone, whose vibrato is faster than others go.
                let least = if (project.name.as_str(), id.0) == ("EARTH BOUND", 1) { 0.8 } else { 0.85 };
                if pitch < least || volume < 0.98 {
                    poor.lock().unwrap().push(id.0);
                }
            }
        };
        std::thread::scope(|scope| (0..4).for_each(|_| drop(scope.spawn(work))));
        let poor = poor.into_inner().unwrap();
        assert!(poor.is_empty(), "{}: songs {poor:?} differ", project.name);
    });
}
