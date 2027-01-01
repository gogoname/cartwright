//! The open project, and loading one in the background.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread;

use anyhow::{Context, Result, anyhow};
use cartwright_core::project::EXTENSION;
use cartwright_core::{History, Project, SongId};
use cartwright_engine::SoundBank;
use cartwright_formats::{Progress, RomImage};

/// Console limits exceeded by a song, at one point in the history.
type LimitsOf = ((SongId, u64), Vec<String>);

pub struct Document {
    pub project: Project,
    pub bank: Arc<SoundBank>,
    /// Where the project is saved. `None` when freshly extracted.
    pub path: Option<PathBuf>,
    /// File name suggested for the first save.
    pub suggested_name: String,
    pub history: History,
    limits: RefCell<Option<LimitsOf>>,
}

impl Document {
    pub fn new(project: Project, path: Option<PathBuf>, source: &Path) -> Self {
        let stem = source.file_stem().map_or("Untitled".into(), |s| s.to_string_lossy());
        Self {
            bank: Arc::new(SoundBank::new(&project)),
            suggested_name: format!("{stem}.{EXTENSION}"),
            project,
            path,
            history: History::default(),
            limits: RefCell::new(None),
        }
    }

    /// Worked out again only when the song changes.
    pub fn console_limits(&self, id: SongId) -> Vec<String> {
        let key = (id, self.history.state());
        let mut cache = self.limits.borrow_mut();
        if cache.as_ref().is_none_or(|(known, _)| *known != key) {
            let limits = self.project.songs.get(&id).map(|song| self.project.console_limits(song));
            *cache = Some((key, limits.unwrap_or_default()));
        }
        cache.as_ref().map(|(_, limits)| limits.clone()).unwrap_or_default()
    }

    pub fn save(&mut self, path: PathBuf) -> Result<()> {
        self.project.save(&path)?;
        self.path = Some(path);
        self.history.mark_saved();
        Ok(())
    }
}

enum Event {
    Progress(Progress),
    Done(Result<Box<Document>>),
}

/// A file being opened on another thread.
pub struct Loading {
    pub name: String,
    pub progress: f32,
    events: Receiver<Event>,
}

impl Loading {
    pub fn start(path: PathBuf) -> Self {
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let (sender, events) = channel();
        thread::spawn(move || {
            let result = open(&path, &mut |progress| {
                let _ = sender.send(Event::Progress(progress));
            });
            let _ = sender.send(Event::Done(result.map(Box::new)));
        });
        Self { name, progress: 0.0, events }
    }

    /// The result, once there is one.
    pub fn poll(&mut self) -> Option<Result<Box<Document>>> {
        loop {
            match self.events.try_recv() {
                Ok(Event::Progress(p)) => self.progress = p.done as f32 / p.total.max(1) as f32,
                Ok(Event::Done(result)) => return Some(result),
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => {
                    return Some(Err(anyhow!("something went wrong while reading {}", self.name)));
                }
            }
        }
    }
}

fn open(path: &Path, progress: &mut dyn FnMut(Progress)) -> Result<Document> {
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case(EXTENSION)) {
        let project = Project::load(path)?;
        return Ok(Document::new(project, Some(path.to_owned()), path));
    }
    let rom = RomImage::open(path)?;
    let (driver, candidate) = cartwright_formats::detect(&rom).with_context(|| {
        format!(
            "{} was read, but its sound driver isn't one Cartwright knows. The game probably uses its own music format",
            path.display()
        )
    })?;
    let project = driver.extract(&rom, &candidate, progress)?;
    Ok(Document::new(project, None, path))
}
