use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use cartwright_core::project::EXTENSION;
use cartwright_core::{Category, Project, SongId, wav};
use cartwright_engine::{Mode, RenderOptions, SoundBank, render};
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
        ["render", project, options @ ..] => render_songs(Path::new(project), options)?,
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

fn render_songs(path: &Path, options: &[&str]) -> Result<()> {
    let mut settings = RenderOptions::default();
    let mut folder = PathBuf::from(".");
    let mut numbers = Vec::new();
    let mut options = options.iter();
    while let Some(option) = options.next() {
        let mut value = || options.next().with_context(|| format!("{option} needs a value"));
        match *option {
            "-d" | "--folder" => folder = PathBuf::from(value()?),
            "--clean" => settings.mode = Mode::Clean,
            "--loops" => settings.loops = value()?.parse().context("--loops needs a whole number")?,
            "--fade" => {
                let seconds: f64 = value()?.parse().context("--fade needs a number")?;
                ensure!((0.0..=60.0).contains(&seconds), "--fade must be from 0 to 60 seconds");
                settings.fade_seconds = seconds;
            }
            number => {
                let number = number.parse().with_context(|| format!("unknown option {number}"))?;
                numbers.push(SongId(number));
            }
        }
    }
    ensure!(!numbers.is_empty(), "give song numbers; `cartwright songs` lists them");

    let project = Project::load(path)?;
    let bank = Arc::new(SoundBank::new(&project));
    std::fs::create_dir_all(&folder).with_context(|| format!("could not create {}", folder.display()))?;
    let started = Instant::now();
    for id in &numbers {
        let song = project.songs.get(id).with_context(|| format!("there is no song {}", id.0))?;
        let audio = render(&project, &bank, song, &settings);
        let pcm: Vec<i16> = audio.iter().flatten().map(|s| (s * 32767.0).round() as i16).collect();
        let kind = if settings.mode == Mode::Clean { " (clean)" } else { "" };
        let file = folder.join(format!("Song {:03}{kind}.wav", id.0));
        let save = || -> Result<()> {
            let mut out = BufWriter::new(File::create(&file)?);
            wav::write(&mut out, 2, settings.rate, 60, None, &pcm)?;
            out.into_inner().map_err(|e| e.into_error())?;
            Ok(())
        };
        save().with_context(|| format!("could not save {}", file.display()))?;
        println!("{}", file.display());
    }
    println!("Saved {} file(s) in {:.1} s", numbers.len(), started.elapsed().as_secs_f64());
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
