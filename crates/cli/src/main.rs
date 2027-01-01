use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use cartwright_core::project::EXTENSION;
use cartwright_core::{Category, History, Project, SongId};
use cartwright_engine::{Mode, RenderOptions, SoundBank};
use cartwright_exchange::{Export, Instruments, Progress, Style, midi};
use cartwright_formats::{RomImage, detect, drivers};

const USAGE: &str = "\
Cartwright: extracts songs and instruments from game ROMs

Usage:
  cartwright info <rom>                     Show what was found in a ROM
  cartwright extract <rom> [options]        Save a ROM's music as a project
      -o, --output <file>                   Default: the ROM's name, in this folder
      --table <offset>                      Song table location, if detection fails
      --force                               Replace an existing project
  cartwright render <project> <song number>... [options]
                                            Save songs as WAV files
      -d, --folder <folder>                 Where to save. Default: this folder
      --clean                               Full quality instead of console sound
      --loops <count>                       Default: 2
      --fade <seconds>                      Default: 8
  cartwright export <project> [song number]... [options]
                                            Save songs or instruments for other software
      --wav, --midi, --sf2                  What to save. SF2 holds the songs' instruments,
                                            or every instrument if no song is given
      --music                               All music instead of numbered songs
      --exact                               MIDI with the game's own volumes and loops, to bring
                                            back to Cartwright rather than use elsewhere
                                            and all the options of `render`
  cartwright import <project> <MIDI file> [options]
                                            Add a MIDI file to a project as a new song
      --like <song number>                  Use the instruments of this song
  cartwright songs <project>                List a project's songs
  cartwright check <project>                Summarise a project and its warnings
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<()> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        [] | ["help" | "-h" | "--help"] => print!("{USAGE}"),
        ["info", rom] => info(Path::new(rom))?,
        ["extract", rom, options @ ..] => extract(Path::new(rom), options)?,
        ["render", project, options @ ..] => export(Path::new(project), options, true)?,
        ["export", project, options @ ..] => export(Path::new(project), options, false)?,
        ["import", project, file, options @ ..] => import(Path::new(project), Path::new(file), options)?,
        ["songs", project] => songs(&Project::load(Path::new(project))?),
        ["check", project] => check(&Project::load(Path::new(project))?),
        _ => bail!("unknown command\n\n{USAGE}"),
    }
    Ok(())
}

fn info(path: &Path) -> Result<()> {
    let rom = RomImage::open(path)?;
    let code = if rom.game_code.is_empty() { String::new() } else { format!(" [{}]", rom.game_code) };
    let size = rom.data.len() as f64 / f64::from(1 << 20);
    println!("{}{code}, {}, {size} MB", rom.title, rom.system);
    let mut found = false;
    for driver in drivers().iter().filter(|d| d.system() == rom.system) {
        for candidate in driver.detect(&rom) {
            found = true;
            println!(
                "{}: {} songs at {:#x} (confidence {:.0}%)",
                driver.name(),
                candidate.songs,
                candidate.offset,
                candidate.confidence * 100.0
            );
        }
    }
    if !found {
        println!("{NOT_RECOGNISED}");
    }
    Ok(())
}

const NOT_RECOGNISED: &str = "sound driver not recognised: this game probably uses its own music format";

fn extract(path: &Path, options: &[&str]) -> Result<()> {
    let mut output = PathBuf::from(path.file_stem().context("no ROM file given")?).into_os_string();
    output.push(format!(".{EXTENSION}"));
    let mut output = PathBuf::from(output);
    let mut table = None;
    let mut force = false;
    let mut options = options.iter();
    while let Some(option) = options.next() {
        let mut value = || options.next().with_context(|| format!("{option} needs a value"));
        match *option {
            "-o" | "--output" => output = PathBuf::from(value()?),
            "--table" => table = Some(parse_offset(value()?)?),
            "--force" => force = true,
            other => bail!("unknown option {other}"),
        }
    }
    if output.exists() && !force {
        bail!("{} already exists; use --force to replace it", output.display());
    }

    let rom = RomImage::open(path)?;
    let (driver, candidate) = match table {
        Some(offset) => {
            let driver = drivers().iter().find(|d| d.system() == rom.system).context(NOT_RECOGNISED)?;
            (*driver, driver.candidate_at(&rom, offset)?)
        }
        None => detect(&rom).context(NOT_RECOGNISED)?,
    };
    let project = driver.extract(&rom, &candidate, &mut |_| {})?;
    project.save(&output)?;
    check(&project);
    println!("Saved {}", output.display());
    Ok(())
}

fn export(path: &Path, options: &[&str], wav: bool) -> Result<()> {
    let mut settings = RenderOptions::default();
    let mut export = Export { songs: Vec::new(), folder: ".".into(), wav: None, midi: None, sf2: None };
    let (mut wav, mut exact, mut all) = (wav, false, false);
    let mut options = options.iter();
    while let Some(option) = options.next() {
        let mut value = || options.next().with_context(|| format!("{option} needs a value"));
        match *option {
            "-d" | "--folder" => export.folder = PathBuf::from(value()?),
            "--wav" => wav = true,
            "--midi" => export.midi = Some(Style::Standard),
            "--sf2" => export.sf2 = Some(Instruments::Used),
            "--exact" => exact = true,
            "--music" => all = true,
            "--clean" => settings.mode = Mode::Clean,
            "--loops" => settings.loops = value()?.parse().context("--loops needs a whole number")?,
            "--fade" => {
                let seconds: f64 = value()?.parse().context("--fade needs a number")?;
                ensure!((0.0..=60.0).contains(&seconds), "--fade must be from 0 to 60 seconds");
                settings.fade_seconds = seconds;
            }
            number => {
                let number = number.parse().with_context(|| format!("unknown option {number}"))?;
                if !export.songs.contains(&SongId(number)) {
                    export.songs.push(SongId(number));
                }
            }
        }
    }
    export.wav = wav.then_some(settings);
    ensure!(!exact || export.midi.is_some(), "--exact only applies to --midi");
    if exact {
        export.midi = Some(Style::Exact);
    }
    ensure!(
        export.wav.is_some() || export.midi.is_some() || export.sf2.is_some(),
        "choose what to export: --wav, --midi, --sf2 or several"
    );

    let project = Project::load(path)?;
    if let Some(id) = export.songs.iter().find(|id| !project.songs.contains_key(id)) {
        bail!("there is no song {}", id.0);
    }
    if all {
        let music = project.songs.iter().filter(|(_, s)| s.category == Category::Music && s.note_count() > 0);
        export.songs = music.map(|(id, _)| *id).collect();
    } else if export.songs.is_empty() {
        ensure!(
            export.wav.is_none() && export.midi.is_none(),
            "give song numbers, or --music for all music; `cartwright songs` lists them"
        );
        export.sf2 = Some(Instruments::All);
    }

    let bank = Arc::new(SoundBank::new(&project));
    let started = Instant::now();
    let outcome = export.run(&project, &bank, &Progress::default())?;
    for file in &outcome.files {
        println!("{}", file.display());
    }
    println!("Saved {} file(s) in {:.1} s", outcome.files.len(), started.elapsed().as_secs_f64());
    ensure!(outcome.failed.is_empty(), "some files could not be made:\n{}", outcome.failed.join("\n"));
    Ok(())
}

fn import(path: &Path, file: &Path, options: &[&str]) -> Result<()> {
    let mut like = None;
    let mut options = options.iter();
    while let Some(option) = options.next() {
        let mut value = || options.next().with_context(|| format!("{option} needs a value"));
        match *option {
            "--like" => like = Some(SongId(value()?.parse().context("--like needs a song number")?)),
            other => bail!("unknown option {other}"),
        }
    }
    let mut project = Project::load(path)?;
    let model = match like {
        Some(id) => Some(project.songs.get(&id).with_context(|| format!("there is no song {}", id.0))?),
        None => project.songs.values().find(|s| s.category == Category::Music && s.note_count() > 0),
    };
    let bytes = std::fs::read(file).with_context(|| format!("could not read {}", file.display()))?;
    let name = file.file_stem().unwrap_or_default().to_string_lossy();
    let bank = model.and_then(|song| song.bank);
    let first = model.and_then(|song| song.tracks.iter().find_map(|t| t.instrument_at(u32::MAX)));
    let imported = midi::import(&bytes, &project, &name, bank, first)?;
    let id = History::default().add_song(&mut project, imported.song);
    project.save(path)?;
    println!("Added as song {}", id.0);
    for remark in imported.remarks {
        println!("  {remark}");
    }
    Ok(())
}

fn parse_offset(text: &str) -> Result<u32> {
    let parsed = match text.strip_prefix("0x") {
        Some(hex) => u32::from_str_radix(hex, 16),
        None => text.parse(),
    };
    parsed.with_context(|| format!("{text} is not an offset"))
}

fn songs(project: &Project) {
    println!("{:>5}  {:<24} {:>6} {:>6} {:>8}  Type", "No.", "Name", "Tracks", "Notes", "Length");
    for (id, song) in &project.songs {
        let seconds = song.duration().round() as u64;
        println!(
            "{:>5}  {:<24} {:>6} {:>6} {:>5}:{:02}  {}{}",
            id.0,
            song.name,
            song.tracks.len(),
            song.note_count(),
            seconds / 60,
            seconds % 60,
            match song.category {
                Category::Music => "music",
                Category::SoundEffect => "effect",
            },
            if song.loops() { ", loops" } else { "" }
        );
    }
}

fn check(project: &Project) {
    let music = project.songs.values().filter(|s| s.category == Category::Music).count();
    println!("{} ({})", project.name, project.driver.name);
    println!("  {music} songs and {} sound effects", project.songs.len() - music);
    println!(
        "  {} instruments, {} samples, {} banks",
        project.instruments.len(),
        project.samples.len(),
        project.banks.len()
    );
    println!(
        "  Mixer: {} Hz, {} sample voices, volume {:.0}%, reverb {}",
        project.driver.mix_rate,
        project.driver.max_sample_voices,
        project.driver.master_volume * 100.0,
        project.driver.default_reverb
    );
    println!("  {} warnings", project.warnings.len());
    for warning in &project.warnings {
        println!("    {warning}");
    }
}
