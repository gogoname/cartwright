//! Undoable edits. Every change to a project's music goes through here.

use std::sync::Arc;

use crate::model::{InstrumentId, Project, Song, SongId};

/// Oldest edits are forgotten beyond this.
const LIMIT: usize = 500;

/// What an undo or redo changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Touched {
    Song(SongId),
    Instrument(InstrumentId),
}

enum Change {
    /// `None` before means created; `None` after means deleted.
    Song {
        id: SongId,
        before: Option<Arc<Song>>,
        after: Option<Arc<Song>>,
    },
    InstrumentName {
        id: InstrumentId,
        before: String,
        after: String,
    },
}

struct Entry {
    /// Identifies the project's state once this edit is applied.
    state: u64,
    label: &'static str,
    change: Change,
}

/// Songs are kept whole on both sides of an edit. They are small, neighbouring
/// edits share them, and an undo can then never be subtly wrong.
#[derive(Default)]
pub struct History {
    undo: Vec<Entry>,
    redo: Vec<Entry>,
    /// State before the oldest remembered edit.
    base: u64,
    saved: u64,
    next: u64,
    /// Whether the next edit of the same kind may join the last one.
    open: bool,
}

impl History {
    /// Changes a song. Returns whether anything really changed.
    pub fn edit_song<R>(
        &mut self,
        project: &mut Project,
        id: SongId,
        label: &'static str,
        edit: impl FnOnce(&mut Song) -> R,
    ) -> Option<(R, bool)> {
        let song = project.songs.get_mut(&id)?;
        let before = song.clone();
        let result = edit(song);
        song.normalise();
        if *song == before {
            return Some((result, false));
        }
        let after = Some(Arc::new(song.clone()));
        if self.open
            && let Some(Entry {
                state,
                label: last,
                change: Change::Song { id: last_id, before, after: end },
            }) = self.undo.last_mut()
            && (*last, *last_id) == (label, id)
        {
            self.redo.clear();
            if *before == after {
                self.undo.pop();
            } else {
                *end = after;
                self.next += 1;
                *state = self.next;
            }
            return Some((result, true));
        }
        // Share the copy the previous edit already holds, if it matches.
        let before = match self.undo.last() {
            Some(Entry { change: Change::Song { after: Some(shared), .. }, .. }) if **shared == before => {
                shared.clone()
            }
            _ => Arc::new(before),
        };
        self.push(label, Change::Song { id, before: Some(before), after });
        Some((result, true))
    }

    pub fn add_song(&mut self, project: &mut Project, mut song: Song) -> SongId {
        song.normalise();
        let id = SongId(project.songs.keys().next_back().map_or(0, |last| last.0 + 1));
        self.open = false;
        self.push("Add song", Change::Song { id, before: None, after: Some(Arc::new(song.clone())) });
        project.songs.insert(id, song);
        id
    }

    pub fn delete_song(&mut self, project: &mut Project, id: SongId) {
        if let Some(song) = project.songs.remove(&id) {
            self.open = false;
            self.push("Delete song", Change::Song { id, before: Some(Arc::new(song)), after: None });
        }
    }

    pub fn rename_instrument(&mut self, project: &mut Project, id: InstrumentId, name: &str) {
        let Some(instrument) = project.instruments.get_mut(&id).filter(|i| i.name != name) else { return };
        let before = std::mem::replace(&mut instrument.name, name.to_owned());
        if self.open
            && let Some(Entry { state, change: Change::InstrumentName { id: last, after, .. }, .. }) =
                self.undo.last_mut()
            && *last == id
        {
            *after = name.to_owned();
            self.next += 1;
            *state = self.next;
            self.redo.clear();
            return;
        }
        self.push("Rename instrument", Change::InstrumentName { id, before, after: name.to_owned() });
    }

    fn push(&mut self, label: &'static str, change: Change) {
        self.next += 1;
        self.undo.push(Entry { state: self.next, label, change });
        self.redo.clear();
        self.open = true;
        if self.undo.len() > LIMIT {
            self.base = self.undo.remove(0).state;
        }
    }

    /// Ends a run of joined edits, e.g. when a slider is released.
    pub fn seal(&mut self) {
        self.open = false;
    }

    pub fn undo(&mut self, project: &mut Project) -> Option<Touched> {
        self.open = false;
        let entry = self.undo.pop()?;
        let touched = entry.change.apply(project, true);
        self.redo.push(entry);
        Some(touched)
    }

    pub fn redo(&mut self, project: &mut Project) -> Option<Touched> {
        self.open = false;
        let entry = self.redo.pop()?;
        let touched = entry.change.apply(project, false);
        self.undo.push(entry);
        Some(touched)
    }

    pub fn undo_label(&self) -> Option<&'static str> {
        self.undo.last().map(|e| e.label)
    }

    pub fn redo_label(&self) -> Option<&'static str> {
        self.redo.last().map(|e| e.label)
    }

    /// Changes whenever the project does.
    pub fn state(&self) -> u64 {
        self.undo.last().map_or(self.base, |e| e.state)
    }

    pub fn is_modified(&self) -> bool {
        self.state() != self.saved
    }

    pub fn mark_saved(&mut self) {
        self.saved = self.state();
        self.open = false;
    }

    /// For a project that already differs from its file, such as a recovered one.
    pub fn mark_unsaved(&mut self) {
        self.saved = u64::MAX;
    }
}

impl Change {
    fn apply(&self, project: &mut Project, backwards: bool) -> Touched {
        match self {
            Change::Song { id, before, after } => {
                match if backwards { before } else { after } {
                    Some(song) => project.songs.insert(*id, Song::clone(song)),
                    None => project.songs.remove(id),
                };
                Touched::Song(*id)
            }
            Change::InstrumentName { id, before, after } => {
                if let Some(instrument) = project.instruments.get_mut(id) {
                    instrument.name.clone_from(if backwards { before } else { after });
                }
                Touched::Instrument(*id)
            }
        }
    }
}
