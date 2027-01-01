//! Runs each SNES game's own sound driver next to ours, and compares what they tell
//! the sound chip. Needs the games in the `roms` folder.

mod spc700;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use cartwright_core::{Project, Song, SongId, Track};
use cartwright_engine::snes::{Trace, trace};
use cartwright_engine::{Sequence, SoundBank};
use cartwright_formats::snes::{nspc, rare, square};
use cartwright_formats::{RomImage, System, detect};
use spc700::Spc700;

/// Samples this slow can't be heard.
const TOO_LOW: i32 = 0x10;
/// Seconds of each song to compare. Rare's are few enough to go on until they loop.
const SECONDS: f64 = 60.0;
const RARE_SECONDS: f64 = 420.0;

/// What the driver has told the chip after one update.
struct Frame {
    dsp: [u8; 128],
    key_on: u8,
    /// Progress towards the next tick, in 1/256.
    phase: u8,
}

/// Starts a song in Nintendo's driver, and gives where it keeps its `Frame::phase`.
fn start_nspc(rom: &RomImage, song: SongId) -> (Spc700, usize) {
    let chip = nspc::chip_memory(rom, song).expect("the song came from this ROM");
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
    (cpu, phase)
}

/// The same for Square's.
fn start_square(rom: &RomImage, song: SongId) -> (Spc700, usize) {
    let (memory, entry) = square::chip_memory(rom, song).expect("the song came from this ROM");
    let mut cpu = Spc700::new(memory, entry);
    for _ in 0..20 {
        cpu.run_frame();
    }
    // Play this song at full volume. The game would then send its data, but here it
    // says at once that there's no more, as it's already in place.
    cpu.ports = [0x10, song.0 as u8, 0xFF, 0];
    cpu.reply = [1, 0xF0, 0, 0];
    (cpu, 0x47)
}

/// The same for Rare's.
fn start_rare(rom: &RomImage, song: SongId) -> (Spc700, usize) {
    let (mut memory, entry) = rare::chip_memory(rom, song).expect("the song came from this ROM");
    // It starts once the first port changes from what it was, so say that was 0.
    let read = usize::from(entry) + 4;
    assert_eq!(memory[read..read + 2], [0xE4, 0xF4]);
    memory[read..read + 2].copy_from_slice(&[0xE8, 0]);
    let mut cpu = Spc700::new(memory, entry);
    cpu.ports = [1, 0xFE, 0, 0];
    (cpu, 0x26)
}

fn run_driver(project: &Project, rom: &RomImage, song: SongId, updates: usize) -> Vec<Frame> {
    let start = match project.driver.id.as_str() {
        "square" => start_square,
        "rare" => start_rare,
        _ => start_nspc,
    };
    let (mut cpu, phase) = start(rom, song);
    let mut frames = Vec::new();
    while frames.len() < updates + 500 {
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

fn compare(project: &Project, rom: &RomImage, id: SongId, verbose: bool) -> Score {
    let song = &project.songs[&id];
    let bank = Arc::new(SoundBank::new(project));
    let sequence = Arc::new(Sequence::new(project, song, &bank));
    let seconds = if project.driver.id == "rare" { RARE_SECONDS } else { SECONDS };
    let updates = (project.driver.frame_rate * seconds) as usize;
    let real = run_driver(project, rom, id, updates);
    let ours = |phase| trace(&project.driver, bank.clone(), sequence.clone(), updates, phase);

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
        let found = score(&trace, &real[*start..], late, song, false);
        if found.wrong_notes < best.wrong_notes {
            best = if verbose { score(&trace, &real[*start..], late, song, true) } else { found };
        }
    }
    best
}

fn score(ours: &[Trace], real: &[Frame], late: usize, song: &Song, verbose: bool) -> Score {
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
            // Notes of instruments that don't exist make no sound in the game either.
            let silent = started.dsp[v << 4 | 2] == 0 && started.dsp[v << 4 | 3] == 0;
            if voice.started != real_start && !silent {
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
            let speed = frame.dsp[0x6C] & 0x1F;
            let noise = (frame.dsp[0x3D] >> v & 1 != 0).then_some(speed);
            if voice.noise != noise {
                score.far += 1;
                show(
                    1,
                    format_args!(
                        "{i} (tick {}) voice {v}: noise {:?} not {noise:?}",
                        trace.ticks, voice.noise
                    ),
                );
            } else if voice.pitch != pitch && noise.is_none() && pitch >= TOO_LOW {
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
        // Nothing else matters while the echo is silent, nor do voices that the song
        // doesn't use, or is done with. The driver also waits for the chip before it
        // changes the delay.
        let playing = |t: &Track| t.loop_range.is_some() || trace.ticks < t.end;
        let used = song.tracks.iter().enumerate().filter(|(_, t)| playing(t));
        let used = used.fold(0, |used, (i, _)| used | 1u8 << i);
        let main = real[i + late].dsp[0x0C];
        if trace.main_volume != main && trace.voices.iter().any(|v| v.held) {
            score.wrong_echo += 1;
            show(3, format_args!("{i} (tick {}): main volume {} not {main}", trace.ticks, trace.main_volume));
        }
        let [left, right, feedback, sent] = [0x2C, 0x3C, 0x0D, 0x4D].map(|r| real[i + late].dsp[r]);
        let echo = [left, right, feedback, sent & used];
        let mut told = trace.echo;
        told[3] &= used;
        if told != echo && [left, right] != [0, 0] {
            score.wrong_echo += 1;
            if last_echo.replace((told, echo)) != Some((told, echo)) {
                show(3, format_args!("{i} (tick {}): echo {:x?} not {echo:x?}", trace.ticks, told));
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
                let check = |id: SongId| {
                    let score = compare(&project, &rom, id, only.is_some());
                    println!("{} {}: {score:?}", rom.title, id.0);
                    assert!(score.wrong_notes <= 1 && score.wrong_echo == 0, "song {}: {score:?}", id.0);
                    let share = match (project.driver.id.as_str(), id.0) {
                        // This one in Super Metroid changes its volume under held notes,
                        // which the driver only notices at the next ones.
                        ("nspc", 2005) => 0.06,
                        // Sound effects in Final Fantasy III, which sway or rise without
                        // ever repeating, so they can't match once ours loop.
                        ("square", 30 | 57 | 64 | 73) => 0.5,
                        _ => 0.01,
                    };
                    assert!(score.far as f64 <= share * score.values as f64, "song {}: {score:?}", id.0);
                };
                let songs: Vec<_> =
                    project.songs.keys().copied().filter(|id| only.is_none_or(|only| id.0 == only)).collect();
                // Some games have far more songs than others, so each gets many threads.
                let threads = std::thread::available_parallelism().map_or(2, |n| n.get());
                let next = AtomicUsize::new(0);
                std::thread::scope(|scope| {
                    for _ in 0..threads {
                        scope.spawn(|| {
                            while let Some(id) = songs.get(next.fetch_add(1, Ordering::Relaxed)) {
                                check(*id);
                            }
                        });
                    }
                });
            });
        }
    });
}
