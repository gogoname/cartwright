//! Saves any number of songs in the formats asked for.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::thread;

use anyhow::{Context, Result, ensure};
use cartwright_core::{InstrumentId, Project, SongId, wav};
use cartwright_engine::{Mode, RenderOptions, SoundBank, render};

use crate::{Style, midi, sf2};

pub type WavOptions = RenderOptions;

#[derive(Clone, Debug)]
pub struct Export {
    pub songs: Vec<SongId>,
    pub folder: PathBuf,
    pub wav: Option<WavOptions>,
    pub midi: Option<Style>,
    /// Instruments as one SF2 file.
    pub sf2: Option<Instruments>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Instruments {
    /// Those the exported songs play.
    Used,
    All,
}

#[derive(Default)]
pub struct Progress {
    pub done: AtomicUsize,
    pub cancel: AtomicBool,
}

#[derive(Debug, Default)]
pub struct Outcome {
    pub files: Vec<PathBuf>,
    /// Files that could not be made, and why. The others are fine.
    pub failed: Vec<String>,
}

enum Task {
    Wav(SongId),
    Midi(SongId),
    Sf2,
}

/// Removes what file systems don't allow in names.
fn safe(name: &str) -> String {
    let allowed = |c: char| if c.is_alphanumeric() || " -_.,'!()&+".contains(c) { c } else { '_' };
    let name: String = name.chars().map(allowed).take(120).collect();
    name.trim_matches([' ', '.']).to_owned()
}

impl Export {
    /// What will be made, and where. Songs with the same name are told apart by number.
    fn tasks(&self, project: &Project) -> Vec<(PathBuf, Task)> {
        let game = safe(&project.name);
        let songs = self.songs.iter().filter_map(|id| Some((*id, safe(&project.songs.get(id)?.name))));
        let songs: Vec<(SongId, String)> = songs.collect();
        // File names often ignore case.
        let mut uses: HashMap<String, usize> = HashMap::new();
        for (_, name) in &songs {
            *uses.entry(name.to_lowercase()).or_default() += 1;
        }
        let mut tasks = Vec::new();
        for (id, name) in &songs {
            let number = if uses[&name.to_lowercase()] > 1 { format!(" ({})", id.0) } else { String::new() };
            let name = format!("{game} - {name}{number}");
            if let Some(options) = &self.wav {
                let kind = if options.mode == Mode::Clean { " (clean)" } else { "" };
                tasks.push((self.folder.join(format!("{name}{kind}.wav")), Task::Wav(*id)));
            }
            if self.midi.is_some() {
                tasks.push((self.folder.join(format!("{name}.mid")), Task::Midi(*id)));
            }
        }
        if self.sf2.is_some() {
            tasks.push((self.folder.join(format!("{game}.sf2")), Task::Sf2));
        }
        tasks
    }

    pub fn paths(&self, project: &Project) -> Vec<PathBuf> {
        self.tasks(project).into_iter().map(|(path, _)| path).collect()
    }

    /// Replaces existing files of the same names.
    pub fn run(&self, project: &Project, bank: &Arc<SoundBank>, progress: &Progress) -> Result<Outcome> {
        fs::create_dir_all(&self.folder)
            .with_context(|| format!("could not create {}", self.folder.display()))?;
        let tasks = self.tasks(project);
        ensure!(!tasks.is_empty(), "there is nothing to export");
        let next = AtomicUsize::new(0);
        let results = Mutex::new(Vec::new());
        // Leave a core free, so playback and the interface stay smooth.
        let workers = thread::available_parallelism().map_or(1, |n| n.get().saturating_sub(1)).clamp(1, 8);
        thread::scope(|scope| {
            for _ in 0..workers.min(tasks.len()) {
                scope.spawn(|| {
                    while !progress.cancel.load(Relaxed) {
                        let index = next.fetch_add(1, Relaxed);
                        let Some((path, task)) = tasks.get(index) else { break };
                        let result = self.make(project, bank, task).and_then(|bytes| {
                            fs::write(path, bytes)
                                .with_context(|| format!("could not save {}", path.display()))
                        });
                        results.lock().unwrap_or_else(|e| e.into_inner()).push((index, result));
                        progress.done.fetch_add(1, Relaxed);
                    }
                });
            }
        });
        let mut results = results.into_inner().unwrap_or_else(|e| e.into_inner());
        results.sort_by_key(|(index, _)| *index);
        let mut outcome = Outcome::default();
        for (index, result) in results {
            let path = &tasks[index].0;
            match result {
                Ok(()) => outcome.files.push(path.clone()),
                Err(error) => outcome.failed.push(format!("{}: {error:#}", file_name(path))),
            }
        }
        Ok(outcome)
    }

    fn make(&self, project: &Project, bank: &Arc<SoundBank>, task: &Task) -> Result<Vec<u8>> {
        match task {
            Task::Wav(id) => {
                let options = self.wav.unwrap_or_default();
                let audio = render(project, bank, &project.songs[id], &options);
                let pcm: Vec<i16> = audio.iter().flatten().map(|s| (s * 32767.0).round() as i16).collect();
                let mut out = Vec::with_capacity(pcm.len() * 2 + 44);
                wav::write(&mut out, 2, options.rate, 60, None, &pcm)?;
                Ok(out)
            }
            Task::Midi(id) => midi::export(project, &project.songs[id], self.midi.unwrap_or_default()),
            Task::Sf2 => {
                let instruments: BTreeSet<InstrumentId> = match self.sf2 {
                    Some(Instruments::Used) => {
                        let songs = self.songs.iter().filter_map(|id| project.songs.get(id));
                        songs
                            .flat_map(|s| &s.tracks)
                            .flat_map(|t| t.notes.iter().filter_map(|n| t.instrument_of(n)))
                            .collect()
                    }
                    _ => project.instruments.keys().copied().collect(),
                };
                sf2::export(project, &instruments)
            }
        }
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}
