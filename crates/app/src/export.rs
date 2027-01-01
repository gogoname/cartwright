//! Exporting songs and instruments, in the background.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::thread::{self, JoinHandle};

use anyhow::{Result, anyhow};
use cartwright_core::{Category, Project, SongId};
use cartwright_engine::{Mode, RenderOptions};
use cartwright_exchange::{Export, Instruments, Outcome, Progress, Style};
use eframe::egui::{self, DragValue, RichText, Ui};

use crate::document::Document;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Choice {
    Current,
    Starred,
    Music,
}

/// What the export window is set to. Kept while the app is open.
pub struct Settings {
    pub choice: Choice,
    pub wav: bool,
    pub midi: bool,
    pub sf2: bool,
    audio: RenderOptions,
    style: Style,
    instruments: Instruments,
    pub folder: Option<PathBuf>,
    /// Files that exist already, worked out when the settings change.
    replaced: Option<(Vec<PathBuf>, usize)>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            choice: Choice::Current,
            wav: true,
            midi: false,
            sf2: false,
            audio: RenderOptions::default(),
            style: Style::Standard,
            instruments: Instruments::Used,
            folder: None,
            replaced: None,
        }
    }
}

pub enum Answer {
    Export,
    Cancel,
}

fn plural(count: usize, thing: &str) -> String {
    format!("{count} {thing}{}", if count == 1 { "" } else { "s" })
}

impl Settings {
    /// Call when the window opens.
    pub fn prepare(&mut self, document: &Document, mode: Mode) {
        self.audio.mode = mode;
        self.replaced = None;
        if self.folder.is_none() {
            self.folder = document.path.as_ref().and_then(|p| p.parent()).map(Path::to_owned);
        }
    }

    fn songs(&self, project: &Project, current: Option<SongId>, choice: Choice) -> Vec<SongId> {
        let chosen = project.songs.iter().filter(|(id, song)| {
            song.note_count() > 0
                && match choice {
                    Choice::Current => current == Some(**id),
                    Choice::Starred => song.favourite,
                    Choice::Music => song.category == Category::Music,
                }
        });
        chosen.map(|(id, _)| *id).collect()
    }

    /// Bytes of WAV files, roughly.
    fn audio_size(&self, project: &Project, current: Option<SongId>) -> f64 {
        let seconds = |id: &SongId| {
            let song = &project.songs[id];
            if !song.loops() {
                return song.duration();
            }
            song.duration() * f64::from(self.audio.loops) + self.audio.fade_seconds
        };
        let total: f64 = self.songs(project, current, self.choice).iter().map(seconds).sum();
        total * f64::from(self.audio.rate) * 4.0
    }

    /// `None` if something is still missing.
    pub fn export(&self, project: &Project, current: Option<SongId>) -> Option<Export> {
        let export = Export {
            songs: self.songs(project, current, self.choice),
            folder: self.folder.clone()?,
            wav: self.wav.then_some(self.audio),
            midi: self.midi.then_some(self.style),
            sf2: self.sf2.then_some(self.instruments),
        };
        (!export.paths(project).is_empty()).then_some(export)
    }

    pub fn show(&mut self, ui: &mut Ui, project: &Project, current: Option<SongId>) -> Option<Answer> {
        ui.heading("Export");
        ui.add_space(6.0);
        let name = current.and_then(|id| project.songs.get(&id)).map_or("This song", |s| s.name.as_str());
        for (choice, name) in [
            (Choice::Current, name.to_owned()),
            (Choice::Starred, "Starred songs".into()),
            (Choice::Music, "All music".into()),
        ] {
            let count = self.songs(project, current, choice).len();
            let name = if choice == Choice::Current { name } else { format!("{name} ({count})") };
            ui.add_enabled_ui(count > 0, |ui| ui.radio_value(&mut self.choice, choice, name));
        }
        ui.separator();

        ui.checkbox(&mut self.wav, "WAV audio");
        if self.wav {
            ui.indent("wav", |ui| {
                ui.horizontal(|ui| {
                    ui.radio_value(&mut self.audio.mode, Mode::Faithful, "Console sound");
                    ui.radio_value(&mut self.audio.mode, Mode::Clean, "Clean");
                });
                ui.horizontal(|ui| {
                    ui.label("Play loops");
                    ui.add(DragValue::new(&mut self.audio.loops).range(1..=20).suffix("x"));
                    ui.label("then fade for");
                    ui.add(
                        DragValue::new(&mut self.audio.fade_seconds)
                            .range(0.0..=60.0)
                            .speed(0.1)
                            .suffix(" s"),
                    );
                });
            });
        }
        if self.wav && self.audio_size(project, current) > 5e8 {
            let size = self.audio_size(project, current) / 1e9;
            ui.indent("size", |ui| ui.weak(format!("This will take about {size:.1} GB.")));
        }
        ui.checkbox(&mut self.midi, "MIDI");
        if self.midi {
            ui.indent("midi", |ui| {
                ui.radio_value(&mut self.style, Style::Standard, "To use in other software")
                    .on_hover_text("Volumes are converted, and short loops written out, so it sounds right");
                ui.radio_value(&mut self.style, Style::Exact, "To bring back into Cartwright")
                    .on_hover_text("Keeps the game's own numbers and every track's loop");
            });
        }
        ui.checkbox(&mut self.sf2, "Instruments (SF2)").on_hover_text(
            "Load this in a music program along with the MIDI files. Their instrument numbers match",
        );
        if self.sf2 {
            ui.indent("sf2", |ui| {
                ui.radio_value(&mut self.instruments, Instruments::Used, "Only those these songs use");
                ui.radio_value(&mut self.instruments, Instruments::All, "All of the game's instruments");
            });
        }
        ui.separator();

        ui.horizontal(|ui| {
            if ui.button("Choose folder…").clicked() {
                let mut dialog = rfd::FileDialog::new().set_title("Export to");
                if let Some(folder) = &self.folder {
                    dialog = dialog.set_directory(folder);
                }
                self.folder = dialog.pick_folder().or(self.folder.take());
            }
            match &self.folder {
                Some(folder) => ui.add(egui::Label::new(folder.display().to_string()).truncate()),
                None => ui.weak("No folder chosen yet"),
            };
        });
        let export = self.export(project, current);
        let paths = export.as_ref().map(|e| e.paths(project)).unwrap_or_default();
        if self.replaced.as_ref().is_none_or(|(known, _)| *known != paths) {
            let replaced = paths.iter().filter(|p| p.exists()).count();
            self.replaced = Some((paths.clone(), replaced));
        }
        if let Some((_, replaced @ 1..)) = &self.replaced {
            let text = format!("{} there will be replaced.", plural(*replaced, "file"));
            ui.colored_label(ui.visuals().warn_fg_color, text);
        }
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            let label = match paths.len() {
                0 => "Export".into(),
                count => format!("Export {}", plural(count, "file")),
            };
            if ui.add_enabled(export.is_some(), egui::Button::new(label)).clicked() {
                return Some(Answer::Export);
            }
            ui.button("Cancel").clicked().then_some(Answer::Cancel)
        })
        .inner
    }
}

/// An export under way.
pub struct Exporting {
    pub folder: PathBuf,
    total: usize,
    progress: Arc<Progress>,
    thread: Option<JoinHandle<Result<Outcome>>>,
}

impl Exporting {
    pub fn start(export: Export, document: &Document) -> Self {
        // A copy, so editing can go on meanwhile.
        let (project, bank) = (document.project.clone(), document.bank.clone());
        let progress = Arc::new(Progress::default());
        let (folder, total) = (export.folder.clone(), export.paths(&project).len());
        let shared = progress.clone();
        let thread = thread::spawn(move || export.run(&project, &bank, &shared));
        Self { folder, total, progress, thread: Some(thread) }
    }

    pub fn show(&self, ui: &mut Ui) {
        let done = self.progress.done.load(Relaxed);
        let stopping = self.progress.cancel.load(Relaxed);
        if ui.add_enabled(!stopping, egui::Button::new("Stop")).clicked() {
            self.progress.cancel.store(true, Relaxed);
        }
        ui.add(egui::ProgressBar::new(done as f32 / self.total.max(1) as f32).desired_width(140.0));
        ui.label(if stopping { "Stopping".into() } else { format!("Exporting {done} of {}", self.total) });
    }

    /// The result, once there is one.
    pub fn poll(&mut self) -> Option<Result<Finished>> {
        if !self.thread.as_ref()?.is_finished() {
            return None;
        }
        let result =
            self.thread.take()?.join().unwrap_or_else(|_| Err(anyhow!("the export stopped unexpectedly")));
        let stopped = self.progress.cancel.load(Relaxed);
        Some(result.map(|outcome| Finished { folder: self.folder.clone(), outcome, stopped }))
    }
}

/// Files being written are finished before the app closes, so none is left half done.
impl Drop for Exporting {
    fn drop(&mut self) {
        self.progress.cancel.store(true, Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub struct Finished {
    folder: PathBuf,
    outcome: Outcome,
    stopped: bool,
}

impl Finished {
    /// Returns whether to keep showing it.
    pub fn show(&self, ui: &mut Ui) -> bool {
        ui.heading(match (self.stopped, self.outcome.failed.is_empty()) {
            (true, _) => "Export stopped",
            (_, true) => "Export finished",
            (_, false) => "Some files couldn't be exported",
        });
        ui.add_space(6.0);
        ui.label(format!("{} saved in {}", plural(self.outcome.files.len(), "file"), self.folder.display()));
        if !self.outcome.failed.is_empty() {
            egui::ScrollArea::vertical().max_height(240.0).show(ui, |ui| {
                for failure in &self.outcome.failed {
                    ui.label(RichText::new(failure).color(ui.visuals().error_fg_color));
                }
            });
        }
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if ui.button("Open folder").clicked() {
                let program = match std::env::consts::OS {
                    "windows" => "explorer",
                    "macos" => "open",
                    _ => "xdg-open",
                };
                let _ = std::process::Command::new(program).arg(&self.folder).spawn();
                return false;
            }
            !ui.button("Close").clicked()
        })
        .inner
    }
}
