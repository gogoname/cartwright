//! Keeps a spare copy of unsaved work, so a crash or power cut loses little of it.
//!
//! Each running copy of the program owns three files named after it: the project, a
//! note of where it was saved, and a lock that is freed however the program ends.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use cartwright_core::project::EXTENSION;

use crate::document::Document;

const INTERVAL: Duration = Duration::from_secs(20);

/// Work left behind by a copy of the program that didn't close properly.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    stem: PathBuf,
    pub name: String,
    pub path: Option<PathBuf>,
    pub saved: SystemTime,
}

impl Found {
    pub fn project(&self) -> PathBuf {
        self.stem.with_extension(EXTENSION)
    }

    pub fn delete(&self) {
        for extension in [EXTENSION, "txt", "lock"] {
            let _ = fs::remove_file(self.stem.with_extension(extension));
        }
    }
}

pub struct Recovery {
    stem: PathBuf,
    lock: Option<File>,
    /// State of the document last copied, and when.
    copied: Option<u64>,
    last: Instant,
    writer: Option<JoinHandle<Result<(), String>>>,
}

pub fn folder() -> Option<PathBuf> {
    let var = |name| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let data = if cfg!(windows) {
        var("LOCALAPPDATA")
    } else {
        var("XDG_DATA_HOME").or_else(|| Some(var("HOME")?.join(".local/share")))
    };
    Some(data?.join("Cartwright").join("recovery"))
}

impl Recovery {
    pub fn new(folder: &Path) -> std::io::Result<Self> {
        fs::create_dir_all(folder)?;
        // The time keeps the name unique even if the system reuses a process number.
        let time = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos();
        let stem = folder.join(format!("{}-{time}", std::process::id()));
        let lock = File::create(stem.with_extension("lock"))?;
        lock.try_lock()?;
        Ok(Self { stem, lock: Some(lock), copied: None, last: Instant::now(), writer: None })
    }

    /// Copies left by programs no longer running, newest first.
    pub fn find(folder: &Path) -> Vec<Found> {
        let Ok(entries) = fs::read_dir(folder) else { return Vec::new() };
        let mut found: Vec<Found> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|e| e == "lock"))
            .filter(|path| File::open(path).is_ok_and(|lock| lock.try_lock().is_ok()))
            .filter_map(|path| {
                let stem = path.with_extension("");
                let read = || {
                    let note = fs::read_to_string(stem.with_extension("txt")).ok()?;
                    let (name, path) = note.split_once('\n')?;
                    let saved = fs::metadata(stem.with_extension(EXTENSION)).ok()?.modified().ok()?;
                    let path = Some(path).filter(|p| !p.is_empty()).map(PathBuf::from);
                    Some(Found { stem: stem.clone(), name: name.into(), path, saved })
                };
                let found = read();
                if found.is_none() {
                    // Closed before there was anything to keep.
                    let _ = fs::remove_file(path);
                }
                found
            })
            .collect();
        found.sort_by_key(|f| std::cmp::Reverse(f.saved));
        found
    }

    /// Call regularly. Copies unsaved work every so often, on another thread.
    pub fn update(&mut self, document: &Document) -> Result<(), String> {
        if self.writer.as_ref().is_some_and(JoinHandle::is_finished) {
            self.wait()?;
        }
        if self.last.elapsed() < INTERVAL {
            return Ok(());
        }
        self.copy(document)
    }

    fn copy(&mut self, document: &Document) -> Result<(), String> {
        if self.writer.as_ref().is_some_and(|w| !w.is_finished()) {
            return Ok(());
        }
        let result = self.wait();
        let state = document.history.state();
        if !document.history.is_modified() || self.copied == Some(state) {
            return result;
        }
        (self.copied, self.last) = (Some(state), Instant::now());
        let project = document.project.clone();
        let path = document.path.as_deref().and_then(Path::to_str).unwrap_or_default();
        let note = format!("{}\n{path}", project.name.replace('\n', " "));
        let stem = self.stem.clone();
        self.writer = Some(thread::spawn(move || {
            project.save(&stem.with_extension(EXTENSION)).map_err(|e| format!("{e:#}"))?;
            fs::write(stem.with_extension("txt"), note).map_err(|e| e.to_string())
        }));
        result
    }

    fn wait(&mut self) -> Result<(), String> {
        match self.writer.take().map(JoinHandle::join) {
            Some(Ok(result)) => result,
            Some(Err(_)) => Err("the copy could not be written".into()),
            None => Ok(()),
        }
    }

    /// Removes the copy once the work is saved or deliberately dropped.
    pub fn clear(&mut self) {
        let _ = self.wait();
        self.copied = None;
        for extension in ["txt", EXTENSION] {
            let _ = fs::remove_file(self.stem.with_extension(extension));
        }
    }
}

impl Drop for Recovery {
    fn drop(&mut self) {
        // After a crash the copy is exactly what's needed.
        if !thread::panicking() {
            self.clear();
            self.lock = None;
            let _ = fs::remove_file(self.stem.with_extension("lock"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cartwright_core::{Project, SongId};
    use cartwright_formats::testrom::{TestRom, voice};
    use cartwright_formats::{RomImage, detect};

    fn document() -> Document {
        let mut rom = TestRom::default();
        let voices = rom.add(&voice(1, 60, 0, 0, 2, [0, 0, 15, 0]));
        let track = rom.add(&[0xBD, 0, 0xBE, 127, 0xFF, 60, 127, 0xB0, 0xB1]);
        rom.song(voices, 0, &[track]);
        rom.song(voices, 0, &[track]);
        let rom = RomImage::from_bytes(rom.finish()).unwrap();
        let (driver, candidate) = detect(&rom).unwrap();
        let project = driver.extract(&rom, &candidate, &mut |_| {}).unwrap();
        Document::new(project, Some("C:/Music/mine.cartwright".into()), Path::new("mine.cartwright"))
    }

    #[test]
    fn work_survives_a_crash_but_not_a_normal_exit() {
        let folder = std::env::temp_dir().join(format!("cartwright-recovery-{}", std::process::id()));
        let mut document = document();
        let mut recovery = Recovery::new(&folder).unwrap();
        recovery.copy(&document).unwrap();
        assert!(recovery.writer.is_none(), "nothing to keep yet");

        let Document { history, project, .. } = &mut document;
        history.edit_song(project, SongId(0), "Rename", |song| song.name = "Mine".into());
        recovery.copy(&document).unwrap();
        recovery.wait().unwrap();
        assert_eq!(Recovery::find(&folder), [], "still in use by a running program");

        // As the system does when a program dies.
        recovery.lock = None;
        let [found] = Recovery::find(&folder).try_into().unwrap();
        assert_eq!(found.path, document.path);
        assert_eq!(Project::load(&found.project()).unwrap().songs[&SongId(0)].name, "Mine");

        drop(recovery);
        assert_eq!(Recovery::find(&folder), []);
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0, "leaves nothing behind");
        fs::remove_dir(&folder).unwrap();
    }
}
