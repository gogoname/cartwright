//! Runs each SNES game's own sound driver next to ours, and compares what they tell
//! the sound chip. Needs the games in the `roms` folder.

mod spc700;

use std::path::Path;
use std::sync::Arc;

use cartwright_core::Project;
use cartwright_engine::snes::{Trace, trace};
use cartwright_engine::{Sequence, SoundBank};
use cartwright_formats::snes::nspc::chip_memory;
use cartwright_formats::{RomImage, System, detect};
use spc700::Spc700;

/// Updates to compare, 500 a second.
const UPDATES: usize = 500 * 60;

/// What the driver has told the chip after one update.
struct Frame {
    dsp: [u8; 128],
    key_on: u8,
    /// Progress towards the next tick, in 1/256.
    phase: u8,
}

fn run_driver(rom: &RomImage, song: cartwright_core::SongId) -> Vec<Frame> {
    let chip = chip_memory(rom, song).expect("the song came from this ROM");
    let mut cpu = Spc700::new(chip.memory, chip.entry);
    for _ in 0..20 {
        cpu.run_frame();
    }
    // Super Mario World keeps some drums quiet until Mario rides Yoshi.
    if chip.early {
        cpu.ram[0x386] = 1;
    }
    let (port, phase) = if chip.early { (2, 0x49) } else { (0, 0x51) };
    cpu.ports[port] = chip.song;
    let mut frames = Vec::new();
    while frames.len() < UPDATES + 500 {
        cpu.key_on = 0;
        cpu.run_frame();
        frames.push(Frame { dsp: cpu.dsp, key_on: cpu.key_on, phase: cpu.ram[phase] });
    }
    frames
}

#[derive(Default, Debug)]
struct Score {
    notes: usize,
    wrong_notes: usize,
    values: usize,
    wrong_pitches: usize,
    wrong_volumes: usize,
    wrong_echo: usize,
    /// Volumes more than 2 away, and pitches by more than vibrato makes when slightly
    /// out of step. The driver holds it still on ticks where it reads a tie.
    far: usize,
    /// The largest differences found.
    cents: f64,
    volume: i32,
}

fn compare(project: &Project, rom: &RomImage, id: cartwright_core::SongId, verbose: bool) -> Score {
    let song = &project.songs[&id];
    let bank = Arc::new(SoundBank::new(project));
    let sequence = Arc::new(Sequence::new(project, song, &bank));
    let real = run_driver(rom, id);
    let ours = |phase| trace(&project.driver, bank.clone(), sequence.clone(), UPDATES, phase);

    // Find the driver's first tick of the song by counting back from its first note.
    let started = |t: &Trace| t.voices.iter().any(|v| v.started);
    let first = ours(0);
    let before = first.iter().find(|t| started(t)).expect("the song has notes").ticks;
    let sounding = real.iter().position(|f| f.key_on != 0).expect("the driver plays nothing");
    let ticks: Vec<usize> = (1..=sounding).filter(|i| real[*i].phase < real[*i - 1].phase).collect();
    let mut best = Score { wrong_notes: usize::MAX, ..Score::default() };
    // Notes reach the chip on the same update or the one after.
    for late in 0..=1 {
        let mine: Vec<usize> = ticks.iter().copied().filter(|t| t + late <= sounding).collect();
        let Some(start) = mine.len().checked_sub(before as usize).and_then(|i| mine.get(i)) else { continue };
        let trace = ours(real[*start].phase);
        let found = score(&trace, &real[*start..], late, song.tracks.len(), false);
        if found.wrong_notes < best.wrong_notes {
            best =
                if verbose { score(&trace, &real[*start..], late, song.tracks.len(), true) } else { found };
        }
    }
    best
}

fn score(ours: &[Trace], real: &[Frame], late: usize, tracks: usize, verbose: bool) -> Score {
    let mut score = Score::default();
    let mut shown = [0; 4];
    let mut show = |kind: usize, text: std::fmt::Arguments| {
        if verbose && shown[kind] < 12 {
            println!("{text}");
            shown[kind] += 1;
        }
    };
    let mut last_echo = None;
    for (i, (trace, frame)) in ours.iter().zip(real).enumerate() {
        let started = &real[i + late];
        for (v, voice) in trace.voices.iter().enumerate() {
            let real_start = started.key_on >> v & 1 != 0;
            score.notes += usize::from(real_start);
            if voice.started != real_start {
                score.wrong_notes += 1;
                show(
                    0,
                    format_args!(
                        "{i} (tick {}) voice {v}: starts {} not {real_start}",
                        trace.ticks, voice.started
                    ),
                );
            }
            if !voice.held {
                continue;
            }
            let register = |r: usize| i32::from(frame.dsp[v << 4 | r]);
            let pitch = register(2) | (register(3) & 0x3F) << 8;
            let volume = [0, 1].map(|r| i32::from(frame.dsp[v << 4 | r] as i8));
            score.values += 1;
            if voice.pitch != pitch {
                score.wrong_pitches += 1;
                let apart = (1200.0 * (f64::from(voice.pitch) / f64::from(pitch)).log2()).abs();
                score.cents = score.cents.max(apart);
                if apart > 60.0 {
                    score.far += 1;
                    show(
                        1,
                        format_args!(
                            "{i} (tick {}) voice {v}: pitch {:x} not {pitch:x}",
                            trace.ticks, voice.pitch
                        ),
                    );
                }
            }
            if voice.volume != volume {
                score.wrong_volumes += 1;
                let apart = (0..2).map(|i| (voice.volume[i] - volume[i]).abs()).max().unwrap_or(0);
                score.volume = score.volume.max(apart);
                if apart > 2 {
                    score.far += 1;
                    show(
                        2,
                        format_args!(
                            "{i} (tick {}) voice {v}: volume {:?} not {volume:?}",
                            trace.ticks, voice.volume
                        ),
                    );
                }
            }
        }
        // Unused voices don't matter, nor does anything else while it's silent. The
        // driver also waits for the chip before it changes the delay.
        let used = ((1u32 << tracks) - 1) as u8;
        let [left, right, feedback, sent] = [0x2C, 0x3C, 0x0D, 0x4D].map(|r| real[i + late].dsp[r]);
        let echo = [left, right, feedback, sent & used];
        if trace.echo != echo && [left, right] != [0, 0] {
            score.wrong_echo += 1;
            if last_echo.replace((trace.echo, echo)) != Some((trace.echo, echo)) {
                show(3, format_args!("{i} (tick {}): echo {:x?} not {echo:x?}", trace.ticks, trace.echo));
            }
        }
    }
    score
}

#[test]
fn plays_like_the_real_driver() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../roms");
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    let only: Option<u32> = std::env::var("SONG").ok().and_then(|s| s.parse().ok());
    let wanted = std::env::var("GAME").unwrap_or_default();
    std::thread::scope(|scope| {
        for entry in entries.flatten() {
            let wanted = wanted.clone();
            scope.spawn(move || {
                let Ok(rom) = RomImage::open(&entry.path()) else { return };
                if rom.system != System::Snes || !rom.title.contains(&wanted) {
                    return;
                }
                // The extractor's own tests check that supported games are recognised.
                let Some((driver, candidate)) = detect(&rom) else {
                    eprintln!("skipped: {} isn't supported", rom.title);
                    return;
                };
                let project = driver.extract(&rom, &candidate, &mut |_| {}).unwrap();
                let check = |id: cartwright_core::SongId| {
                    let score = compare(&project, &rom, id, only.is_some());
                    println!("{} {}: {score:?}", rom.title, id.0);
                    assert!(score.wrong_notes <= 1 && score.wrong_echo == 0, "song {}: {score:?}", id.0);
                    // One song in Super Metroid changes its volume under held notes, which
                    // the driver only notices at the next ones.
                    let share = if id.0 == 2005 { 0.06 } else { 0.01 };
                    assert!(score.far as f64 <= share * score.values as f64, "song {}: {score:?}", id.0);
                };
                let songs: Vec<_> =
                    project.songs.keys().copied().filter(|id| only.is_none_or(|only| id.0 == only)).collect();
                // Two at a time for each game.
                let (even, odd): (Vec<_>, Vec<_>) = songs.iter().partition(|id| id.0 % 2 == 0);
                std::thread::scope(|scope| {
                    scope.spawn(|| even.into_iter().for_each(check));
                    odd.into_iter().for_each(check);
                });
            });
        }
    });
}
