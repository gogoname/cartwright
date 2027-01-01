use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result};
use cartwright_core::project::EXTENSION;
use cartwright_core::{Category, InstrumentId, Selection, Song, SongId, Touched};
use cartwright_engine::{Mode, Player};
use cartwright_exchange::midi;
use eframe::egui::{self, Align, Key, KeyboardShortcut, Layout, Modifiers, RichText, Ui, ViewportCommand};

use crate::browser::{Browser, Item, Rename};
use crate::document::{Document, Loading};
use crate::export::{Answer, Choice, Exporting, Finished, Settings};
use crate::instrument_view::Playing;
use crate::piano_roll::Editor;
use crate::recovery::{self, Found, Recovery};
use crate::timeline::Timeline;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Songs,
    Instruments,
}

/// Changes requested while drawing, applied once drawing is done.
#[derive(Clone, Debug)]
pub enum Action {
    OpenDialog,
    Open(PathBuf),
    Save,
    SaveAs,
    ExportDialog(Option<Choice>),
    ImportDialog,
    ImportMidi(PathBuf),
    Tab(Tab),
    SelectSong(SongId),
    PlaySong(SongId),
    SelectInstrument(InstrumentId),
    ToggleFavourite(SongId),
    NewSong,
    CopySong(SongId),
    DeleteSong(SongId),
    AddTrack,
    CopyTrack(usize),
    DeleteTrack(usize),
    EditTrack(usize),
    NameInstrument(InstrumentId, String),
    Undo,
    Redo,
    StartRename(Item),
    Rename(Item, String),
    TogglePlay,
    Seek(u32),
    Reload,
    UpdateMutes,
    UpdateVolume,
    Quit,
}

type SongEdit = Box<dyn FnOnce(&mut Song) -> Option<Selection>>;

/// A change to a song requested while drawing. It may say which notes to select.
pub struct PendingEdit {
    song: SongId,
    label: &'static str,
    /// Undone together with the edits of the same kind around it.
    join: bool,
    edit: SongEdit,
}

impl PendingEdit {
    pub fn new(
        song: SongId,
        label: &'static str,
        edit: impl FnOnce(&mut Song) -> Option<Selection> + 'static,
    ) -> Self {
        Self { song, label, join: false, edit: Box::new(edit) }
    }

    pub fn joined(self) -> Self {
        Self { join: true, ..self }
    }
}

enum Dialog {
    Error(String),
    Warnings,
    /// Unsaved changes stand in the way of this action.
    Unsaved(Action),
    Recover(Found),
    Export,
    Exported(Finished),
    /// What to know about a song just imported.
    Imported(Vec<String>),
}

pub struct App {
    pub document: Option<Document>,
    pub player: Option<Player>,
    pub actions: Vec<Action>,
    pub edits: Vec<PendingEdit>,
    pub editor: Editor,
    pub browser: Browser,
    pub tab: Tab,
    pub song: Option<SongId>,
    pub instrument: Option<InstrumentId>,
    pub mode: Mode,
    pub volume: f32,
    pub muted: u32,
    pub soloed: u32,
    pub wants_play: bool,
    pub playing: Playing,
    pub timeline: Timeline,
    /// Last key tried on an instrument, which decides the sound shown.
    pub last_key: u8,
    /// The song was edited since it was loaded, so before starting again the player
    /// must work out afresh what sounds at the playhead.
    stale: bool,
    /// Set after asking to play, until the audio thread confirms.
    starting: bool,
    loading: Option<Loading>,
    export: Settings,
    exporting: Option<Exporting>,
    dialog: Option<Dialog>,
    recovery: Option<Recovery>,
    /// Recovered work being opened, whose copy is no longer needed once it has been.
    recovering: Option<Found>,
    /// Older copies to delete once the recovered work is safe again.
    outdated: Vec<Found>,
    audio_error: Option<String>,
    recovery_error: Option<String>,
    may_close: bool,
    title: String,
}

const OPEN: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::O);
const SAVE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::S);
const UNDO: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Z);
const REDO: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Y);
const REDO_TOO: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::Z);
const SAVE_AS: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::S);

impl App {
    pub fn new(ctx: &egui::Context, file: Option<PathBuf>) -> Self {
        ctx.all_styles_mut(|style| {
            style.spacing.item_spacing = egui::vec2(8.0, 5.0);
            style.spacing.button_padding = egui::vec2(8.0, 3.0);
            style.spacing.interact_size.y = 22.0;
        });
        let mut app = Self::without_audio();
        app.open_audio();
        if let Some(folder) = recovery::folder() {
            app.dialog = Recovery::find(&folder).into_iter().next().map(Dialog::Recover);
            app.recovery = Recovery::new(&folder).ok();
        }
        app.actions.extend(file.map(Action::Open));
        app
    }

    pub fn without_audio() -> Self {
        Self {
            document: None,
            player: None,
            actions: Vec::new(),
            edits: Vec::new(),
            editor: Editor::default(),
            browser: Browser::default(),
            tab: Tab::Songs,
            song: None,
            instrument: None,
            mode: Mode::Faithful,
            volume: 0.8,
            muted: 0,
            soloed: 0,
            wants_play: false,
            playing: Playing::default(),
            timeline: Timeline::default(),
            last_key: 60,
            stale: false,
            starting: false,
            loading: None,
            export: Settings::default(),
            exporting: None,
            dialog: None,
            recovery: None,
            recovering: None,
            outdated: Vec::new(),
            audio_error: None,
            recovery_error: None,
            may_close: false,
            title: String::new(),
        }
    }

    fn open_audio(&mut self) {
        self.playing = Playing::default();
        self.wants_play = false;
        match Player::open() {
            Ok(player) => {
                self.player = Some(player);
                self.audio_error = None;
                self.load_preview();
                self.load_song(0);
                self.update_mutes();
                self.update_volume();
            }
            Err(error) => {
                self.player = None;
                self.audio_error = Some(format!("{error:#}"));
            }
        }
    }

    /// Solo wins over mute for tracks not soloed, as on a mixing desk.
    pub fn silenced(&self) -> u32 {
        self.muted | if self.soloed != 0 { !self.soloed } else { 0 }
    }

    fn update_mutes(&mut self) {
        let silenced = self.silenced();
        if let Some(player) = &mut self.player {
            player.set_muted(silenced);
        }
    }

    fn update_volume(&mut self) {
        // Hearing is roughly logarithmic; squaring makes the slider feel even.
        let volume = self.volume * self.volume;
        if let Some(player) = &mut self.player {
            player.set_volume(volume);
        }
    }

    /// Where playback is in the current song. Each track may loop on its own, so this
    /// follows the longest.
    pub fn position(&self) -> u32 {
        let song = self.document.as_ref().zip(self.song).and_then(|(d, id)| d.project.songs.get(&id));
        let longest = song.and_then(|s| s.tracks.iter().max_by_key(|t| t.end));
        longest.map_or(0, |t| t.position(self.player.as_ref().map_or(0, |p| p.tick())))
    }

    fn apply_edit(&mut self, pending: PendingEdit) {
        let PendingEdit { song: id, label, join, edit } = pending;
        let before = self.snapshot();
        let Some(document) = &mut self.document else { return };
        if !join {
            document.history.seal();
        }
        let result = document.history.edit_song(&mut document.project, id, label, edit);
        if !join {
            document.history.seal();
        }
        let Some((selection, changed)) = result else { return };
        if let Some(selection) = selection {
            self.editor.selection = selection;
        }
        if changed && self.song == Some(id) {
            self.song_changed(before);
        }
    }

    /// What has to be known about the current song before changing it.
    fn snapshot(&self) -> (usize, u32) {
        let song = self.document.as_ref().zip(self.song).and_then(|(d, id)| d.project.songs.get(&id));
        (song.map_or(0, |s| s.tracks.len()), self.position())
    }

    /// Makes the player and views match the current song after it was changed.
    fn song_changed(&mut self, (tracks, position): (usize, u32)) {
        let Some((document, id)) = self.document.as_ref().zip(self.song) else { return };
        let Some(song) = document.project.songs.get(&id) else { return };
        if song.tracks.len() != tracks {
            // Mutes go by track number, which may now mean other tracks.
            (self.muted, self.soloed) = (0, 0);
            self.actions.push(Action::UpdateMutes);
            self.editor.forget();
        }
        let updated = self.player.as_mut().is_none_or(|p| p.update(&document.project, &document.bank, song));
        self.stale = true;
        if !updated {
            let end = song.end();
            self.load_song(position.min(end.saturating_sub(1)).into());
        }
    }

    fn undo(&mut self, backwards: bool) {
        let before = self.snapshot();
        let Some(document) = &mut self.document else { return };
        let (history, project) = (&mut document.history, &mut document.project);
        let touched = if backwards { history.undo(project) } else { history.redo(project) };
        self.editor.forget();
        match touched {
            Some(Touched::Song(id)) => {
                if self.tab != Tab::Songs {
                    self.release_keys();
                    self.tab = Tab::Songs;
                }
                self.show_changed_song(id, before);
            }
            Some(Touched::Instrument(id)) => {
                self.release_keys();
                self.tab = Tab::Instruments;
                self.instrument = Some(id);
            }
            None => {}
        }
    }

    /// Brings up a song that was just changed, added or removed.
    fn show_changed_song(&mut self, id: SongId, before: (usize, u32)) {
        let Some(document) = &self.document else { return };
        let songs = &document.project.songs;
        if songs.contains_key(&id) {
            if self.song == Some(id) {
                self.song_changed(before);
            } else {
                self.browser.reveal(&document.project, Item::Song(id));
                self.select_song(id);
            }
        } else if self.song == Some(id) {
            // Gone, so show its neighbour.
            let next = songs.range(id..).next().or(songs.iter().next_back()).map(|(id, _)| *id);
            self.set_playing(false);
            self.song = None;
            if let Some(next) = next {
                self.select_song(next);
            }
        }
    }

    fn add_song(&mut self, song: Song) {
        let Some(document) = &mut self.document else { return };
        let id = document.history.add_song(&mut document.project, song);
        let before = self.snapshot();
        self.show_changed_song(id, before);
        self.start_rename(Item::Song(id));
    }

    fn import_midi(&mut self, path: &Path) -> Result<()> {
        let document = self
            .document
            .as_mut()
            .context("Open a ROM or project first. The song will be played by that game's instruments")?;
        let bytes = std::fs::read(path).with_context(|| format!("could not read {}", path.display()))?;
        let project = &document.project;
        // Match instruments like the song being looked at.
        let current = self.song.and_then(|id| project.songs.get(&id));
        let used = current.and_then(|s| s.tracks.iter().find_map(|t| t.instrument_at(u32::MAX)));
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        let bank = current.and_then(|s| s.bank);
        let imported = midi::import(&bytes, project, &name, bank, used.or(self.instrument))?;
        let id = document.history.add_song(&mut document.project, imported.song);
        let before = self.snapshot();
        self.tab = Tab::Songs;
        self.release_keys();
        self.show_changed_song(id, before);
        if !imported.remarks.is_empty() {
            self.dialog = Some(Dialog::Imported(imported.remarks));
        }
        Ok(())
    }

    fn new_song(&mut self) {
        let Some(document) = &self.document else { return };
        let project = &document.project;
        // Start from the instruments of the song being looked at.
        let current = self.song.and_then(|id| project.songs.get(&id));
        let used = current.and_then(|s| s.tracks.first()?.instrument_at(u32::MAX));
        let instrument = used.or(self.instrument);
        let count = project.songs.values().filter(|s| s.origin.is_none()).count();
        let mut song = Song::blank(format!("New song {}", count + 1), &project.driver, instrument);
        song.bank = current.and_then(|s| s.bank);
        if let Some(instrument) = instrument {
            let program = project.program_of(song.bank, instrument);
            song.tracks[0].set_instrument(instrument, program, None);
        }
        self.set_playing(false);
        self.add_song(song);
        self.apply_track_choice(0);
    }

    /// Opens a track in the piano roll, zoomed in enough to work on.
    fn apply_track_choice(&mut self, index: usize) {
        self.release_keys();
        let position = self.position();
        let Some((document, id)) = self.document.as_ref().zip(self.song) else { return };
        let Some(song) = document.project.songs.get(&id) else { return };
        let was_open = self.editor.open;
        self.editor.show_track(index);
        let bar = u32::from(song.ticks_per_quarter.max(1)) * 4;
        self.timeline.set_song(song.end().max(1), song.ticks_per_quarter);
        if !was_open && self.timeline.span() > f64::from(bar * 8) {
            let first = song.tracks.get(index).and_then(|t| t.notes.first()).map_or(0, |n| n.start);
            let from = if position > 0 { position } else { first };
            self.timeline.show_range(from / bar * bar, bar * 8);
        }
    }

    fn load_song(&mut self, tick: u64) {
        let (Some(document), Some(id), Some(player)) = (&self.document, self.song, &mut self.player) else {
            return;
        };
        self.stale = false;
        if let Some(song) = document.project.songs.get(&id) {
            player.load(&document.project, &document.bank, song, self.mode, tick);
        }
    }

    fn load_preview(&mut self) {
        if let (Some(document), Some(player)) = (&self.document, &mut self.player) {
            player.load_preview(&document.project.driver, &document.bank, self.mode);
        }
    }

    fn set_playing(&mut self, playing: bool) {
        if playing && !self.wants_play && self.stale {
            self.load_song(self.player.as_ref().map_or(0, |p| p.tick()));
        }
        self.wants_play = playing;
        self.starting = playing;
        if let Some(player) = &mut self.player {
            player.play(playing);
        }
    }

    fn select_song(&mut self, id: SongId) {
        if self.song == Some(id) {
            return;
        }
        self.song = Some(id);
        (self.muted, self.soloed) = (0, 0);
        self.timeline = Timeline::default();
        self.release_keys();
        self.editor.forget();
        self.editor.centre();
        self.update_mutes();
        self.load_song(0);
        // A song that can't sound shouldn't leave the player "playing".
        let silent = self.document.as_ref().is_none_or(|d| d.project.songs[&id].note_count() == 0);
        self.set_playing(self.wants_play && !silent);
    }

    fn show_document(&mut self, document: Document) {
        self.release_keys();
        self.set_playing(false);
        let songs = &document.project.songs;
        self.song = None;
        let music = |song: &Song| song.category == Category::Music && song.note_count() > 0;
        // Start on a proper song rather than a jingle, if there is one.
        let first = songs
            .iter()
            .find(|(_, song)| music(song) && song.duration() >= 10.0)
            .or_else(|| songs.iter().find(|(_, song)| music(song)))
            .map(|(id, _)| *id);
        self.instrument = document.project.instruments.keys().next().copied();
        self.browser = Browser::default();
        self.tab = Tab::Songs;
        self.document = Some(document);
        self.load_preview();
        if let Some(id) = first {
            self.select_song(id);
        }
    }

    fn is_modified(&self) -> bool {
        self.document.as_ref().is_some_and(|d| d.history.is_modified())
    }

    fn rename(&mut self, item: Item, name: &str) {
        self.browser.rename = None;
        let name = name.trim().to_owned();
        if name.is_empty() {
            return;
        }
        match item {
            Item::Song(id) => self.apply_edit(PendingEdit::new(id, "Rename song", |song| {
                song.name = name;
                None
            })),
            Item::Instrument(id) => {
                if let Some(document) = &mut self.document {
                    document.history.seal();
                    document.history.rename_instrument(&mut document.project, id, &name);
                    document.history.seal();
                }
            }
        }
    }

    /// Keeps a name still being typed, so saving or switching away can't lose it.
    fn finish_rename(&mut self) {
        if let Some(Rename { item, text, .. }) = self.browser.rename.take() {
            self.rename(item, &text);
        }
    }

    fn start_rename(&mut self, item: Item) {
        let Some(document) = &self.document else { return };
        let name = match item {
            Item::Song(id) => document.project.songs.get(&id).map(|s| &s.name),
            Item::Instrument(id) => document.project.instruments.get(&id).map(|i| &i.name),
        };
        if let Some(name) = name {
            self.browser.reveal(&document.project, item);
            self.browser.rename = Some(Rename::new(item, name.clone()));
        }
    }

    fn apply(&mut self, action: Action, ctx: &egui::Context) {
        if !matches!(action, Action::Rename(..)) {
            self.finish_rename();
        }
        // Opening or quitting would lose changes, so ask first.
        if matches!(action, Action::OpenDialog | Action::Open(_) | Action::Quit) && self.is_modified() {
            self.dialog = Some(Dialog::Unsaved(action));
            return;
        }
        match action {
            Action::OpenDialog => {
                let chosen = rfd::FileDialog::new()
                    .set_title("Open a ROM or project")
                    .add_filter("ROMs and projects", &["gba", "agb", "nds", "sfc", "smc", "bin", EXTENSION])
                    .add_filter("All files", &["*"])
                    .pick_file();
                if let Some(path) = chosen {
                    self.open(path);
                }
            }
            Action::Open(path) => self.open(path),
            Action::Save => {
                match self.document.as_ref().map(|d| d.path.clone()) {
                    Some(Some(path)) => self.save_to(path),
                    Some(None) => self.save_as(),
                    None => {}
                };
            }
            Action::SaveAs => self.save_as(),
            Action::ExportDialog(choice) => {
                if let Some(document) = self.document.as_ref().filter(|_| self.exporting.is_none()) {
                    self.export.choice = choice.unwrap_or(self.export.choice);
                    self.export.prepare(document, self.mode);
                    self.dialog = Some(Dialog::Export);
                }
            }
            Action::ImportDialog => {
                let dialog = rfd::FileDialog::new().set_title("Import MIDI");
                let chosen = dialog.add_filter("MIDI files", &["mid", "midi", "rmi", "kar"]).pick_file();
                self.actions.extend(chosen.map(Action::ImportMidi));
            }
            Action::ImportMidi(path) => {
                if let Err(error) = self.import_midi(&path) {
                    self.dialog = Some(Dialog::Error(format!("{error:#}")));
                }
            }
            Action::Tab(tab) => {
                self.release_keys();
                self.tab = tab;
            }
            Action::SelectSong(id) => self.select_song(id),
            Action::PlaySong(id) => {
                self.select_song(id);
                self.set_playing(true);
            }
            Action::SelectInstrument(id) => {
                self.release_keys();
                self.instrument = Some(id);
            }
            Action::ToggleFavourite(id) => self.apply_edit(PendingEdit::new(id, "Star song", |song| {
                song.favourite = !song.favourite;
                None
            })),
            Action::NewSong => self.new_song(),
            Action::CopySong(id) => {
                let song = self.document.as_ref().and_then(|d| d.project.songs.get(&id)).cloned();
                if let Some(song) = song {
                    let name = format!("{} copy", song.name);
                    self.add_song(Song { name, origin: None, ..song });
                }
            }
            Action::DeleteSong(id) => {
                let before = self.snapshot();
                if let Some(document) = &mut self.document {
                    document.history.delete_song(&mut document.project, id);
                }
                self.show_changed_song(id, before);
            }
            Action::AddTrack => {
                let Some((document, id)) = self.document.as_ref().zip(self.song) else { return };
                let Some(song) = document.project.songs.get(&id) else { return };
                // Copy the instrument of the track being edited; it's easily changed.
                let count = song.tracks.len();
                let like = song.tracks.get(self.editor.track).or(song.tracks.first());
                let instrument = like.and_then(|t| t.instrument_at(u32::MAX)).or(self.instrument);
                let program = instrument.map_or(0, |i| document.project.program_of(song.bank, i));
                let volume = document.project.driver.new_track_volume();
                self.apply_edit(PendingEdit::new(id, "Add track", move |song| {
                    song.add_track(instrument, program, volume);
                    None
                }));
                self.apply_track_choice(count);
            }
            Action::CopyTrack(index) => {
                let Some(id) = self.song else { return };
                self.apply_edit(PendingEdit::new(id, "Copy track", move |song| {
                    let mut track = song.tracks.get(index)?.clone();
                    track.name = format!("{} copy", track.name);
                    song.tracks.insert(index + 1, track);
                    None
                }));
            }
            Action::DeleteTrack(index) => {
                let Some(id) = self.song else { return };
                self.apply_edit(PendingEdit::new(id, "Delete track", move |song| {
                    if index < song.tracks.len() {
                        song.tracks.remove(index);
                    }
                    None
                }));
            }
            Action::EditTrack(index) => self.apply_track_choice(index),
            Action::NameInstrument(id, name) => {
                if let Some(document) = &mut self.document {
                    document.history.rename_instrument(&mut document.project, id, &name);
                }
            }
            Action::Undo => self.undo(true),
            Action::Redo => self.undo(false),
            Action::StartRename(item) => self.start_rename(item),
            Action::Rename(item, name) => self.rename(item, &name),
            Action::TogglePlay => {
                let ended = self.document.as_ref().zip(self.song).is_some_and(|(document, id)| {
                    let song = &document.project.songs[&id];
                    let tick = self.player.as_ref().map_or(0, |p| p.tick());
                    !song.loops() && tick >= u64::from(song.end())
                });
                if ended && !self.wants_play {
                    self.load_song(0);
                }
                self.set_playing(!self.wants_play);
            }
            Action::Seek(tick) => {
                self.timeline.resume_following();
                self.load_song(tick.into());
            }
            Action::Reload => {
                let tick = self.player.as_ref().map_or(0, |p| p.tick());
                self.release_keys();
                self.load_song(tick);
                self.load_preview();
            }
            Action::UpdateMutes => self.update_mutes(),
            Action::UpdateVolume => self.update_volume(),
            Action::Quit => {
                self.may_close = true;
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
        }
    }

    fn open(&mut self, path: PathBuf) {
        self.recovering = None;
        self.loading = Some(Loading::start(path));
    }

    fn save_as(&mut self) {
        let Some(document) = &self.document else { return };
        let mut dialog = rfd::FileDialog::new()
            .set_title("Save project")
            .add_filter("Cartwright project", &[EXTENSION])
            .set_file_name(&document.suggested_name);
        if let Some(path) = &document.path {
            if let Some(folder) = path.parent() {
                dialog = dialog.set_directory(folder);
            }
            if let Some(name) = path.file_name() {
                dialog = dialog.set_file_name(name.to_string_lossy());
            }
        }
        if let Some(path) = dialog.save_file() {
            self.save_to(path);
        }
    }

    fn save_to(&mut self, path: PathBuf) {
        if let Some(document) = &mut self.document {
            match document.save(path) {
                Ok(()) => {
                    if let Some(recovery) = &mut self.recovery {
                        recovery.clear();
                    }
                }
                Err(error) => self.dialog = Some(Dialog::Error(format!("{error:#}"))),
            }
        }
    }

    /// Everything that happens between frames.
    pub fn update(&mut self, ctx: &egui::Context) {
        if let Some(result) = self.loading.as_mut().and_then(Loading::poll) {
            self.loading = None;
            match result {
                Ok(mut document) => {
                    if let Some(recovery) = &mut self.recovery {
                        recovery.clear();
                    }
                    if let Some(found) = self.recovering.take() {
                        document.path = found.path.clone();
                        document.history.mark_unsaved();
                        self.outdated.push(found);
                    }
                    self.show_document(*document);
                }
                Err(error) => {
                    self.recovering = None;
                    self.dialog = Some(Dialog::Error(format!("{error:#}")));
                }
            }
        }
        if let Some(result) = self.exporting.as_mut().and_then(Exporting::poll) {
            self.exporting = None;
            self.dialog = Some(match result {
                Ok(finished) => Dialog::Exported(finished),
                Err(error) => Dialog::Error(format!("{error:#}")),
            });
        }
        if self.loading.is_some() || self.exporting.is_some() {
            ctx.request_repaint_after(Duration::from_millis(50));
        }

        if let (Some(recovery), Some(document)) = (&mut self.recovery, &self.document) {
            self.recovery_error = recovery.update(document).err().or(self.recovery_error.take());
            if document.history.is_modified() {
                // Keep coming back even if nothing else happens.
                ctx.request_repaint_after(Duration::from_secs(5));
            } else {
                self.outdated.drain(..).for_each(|found| found.delete());
            }
        }

        if self.player.as_ref().is_some_and(Player::failed) {
            // Usually headphones being plugged in or out; try the new default.
            self.open_audio();
        }
        if let Some(player) = &mut self.player {
            player.collect();
            if player.is_playing() {
                self.starting = false;
            } else if self.wants_play && !self.starting {
                self.wants_play = false; // The song reached its end.
            }
        }
        if self.wants_play {
            ctx.request_repaint();
        }

        let dropped = ctx.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf()));
        self.actions.extend(dropped.map(|path| {
            let midi =
                |e: &std::ffi::OsStr| ["mid", "midi", "rmi", "kar"].iter().any(|m| e.eq_ignore_ascii_case(m));
            if path.extension().is_some_and(midi) { Action::ImportMidi(path) } else { Action::Open(path) }
        }));

        let closing = ctx.input(|i| i.viewport().close_requested());
        if closing {
            self.finish_rename();
        }
        if closing && self.is_modified() && !self.may_close {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.dialog = Some(Dialog::Unsaved(Action::Quit));
        }

        if self.dialog.is_none() {
            self.shortcuts(ctx);
        }

        let title = match &self.document {
            Some(d) => {
                format!("{}{} - Cartwright", if d.history.is_modified() { "*" } else { "" }, d.project.name)
            }
            None => "Cartwright".into(),
        };
        if title != self.title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.title = title;
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        let typing = ctx.egui_wants_keyboard_input();
        ctx.input_mut(|input| {
            // The longer shortcut first, or plain Save would take it.
            for (shortcut, action) in
                [(SAVE_AS, Action::SaveAs), (SAVE, Action::Save), (OPEN, Action::OpenDialog)]
            {
                if input.consume_shortcut(&shortcut) {
                    self.actions.push(action);
                }
            }
            // While typing, these belong to the text box.
            if !typing {
                for (shortcut, action) in
                    [(REDO_TOO, Action::Redo), (UNDO, Action::Undo), (REDO, Action::Redo)]
                {
                    if input.consume_shortcut(&shortcut) {
                        self.actions.push(action);
                    }
                }
            }
            if !typing && input.consume_key(Modifiers::NONE, Key::F2) {
                let item = match self.tab {
                    Tab::Songs => self.song.map(Item::Song),
                    Tab::Instruments => self.instrument.map(Item::Instrument),
                };
                self.actions.extend(item.map(Action::StartRename));
            }
            if !typing && self.song.is_some() {
                if input.consume_key(Modifiers::NONE, Key::Space) {
                    self.actions.push(Action::TogglePlay);
                }
                if input.consume_key(Modifiers::NONE, Key::Home) {
                    self.actions.push(Action::Seek(0));
                }
            }
        });
        if !typing && self.tab == Tab::Songs && self.editor.open {
            self.editor_shortcuts(ctx);
        }
    }

    pub fn draw(&mut self, ui: &mut Ui) {
        egui::Panel::top("menu").show(ui, |ui| self.show_menu(ui));
        if self.document.is_some() {
            egui::Panel::bottom("transport").exact_size(44.0).show(ui, |ui| self.show_transport(ui));
            egui::Panel::left("browser").default_size(290.0).show(ui, |ui| self.show_browser(ui));
        }
        egui::CentralPanel::default().show(ui, |ui| match (&self.document, self.tab) {
            (None, _) => self.show_welcome(ui),
            (Some(_), Tab::Songs) => self.show_song(ui),
            (Some(_), Tab::Instruments) => self.show_instrument(ui),
        });
        self.show_dialog(ui.ctx());

        for edit in std::mem::take(&mut self.edits) {
            self.apply_edit(edit);
            ui.ctx().request_repaint();
        }
        // Once the pointer and keyboard are at rest, later edits undo separately.
        let busy = ui.ctx().egui_wants_keyboard_input() || ui.input(|i| i.pointer.any_down());
        if let Some(document) = self.document.as_mut().filter(|_| !busy) {
            document.history.seal();
        }
        for action in std::mem::take(&mut self.actions) {
            self.apply(action, ui.ctx());
            // Actions may change what was just drawn.
            ui.ctx().request_repaint();
        }
    }

    fn show_menu(&mut self, ui: &mut Ui) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if ui.button("Open…").on_hover_text("Open a ROM or project (Ctrl+O)").clicked() {
                self.actions.push(Action::OpenDialog);
            }
            ui.add_enabled_ui(self.document.is_some(), |ui| {
                if ui.button("Save").on_hover_text("Ctrl+S").clicked() {
                    self.actions.push(Action::Save);
                }
                if ui.button("Save as…").on_hover_text("Ctrl+Shift+S").clicked() {
                    self.actions.push(Action::SaveAs);
                }
                ui.separator();
                let hint = "Add a MIDI file as a new song, or drop one here";
                if ui.button("Import…").on_hover_text(hint).clicked() {
                    self.actions.push(Action::ImportDialog);
                }
                let button = ui.add_enabled(self.exporting.is_none(), egui::Button::new("Export…"));
                if button.on_hover_text("Save songs as WAV or MIDI, or instruments as SF2").clicked() {
                    self.actions.push(Action::ExportDialog(None));
                }
            });
            if let Some(document) = &self.document {
                ui.separator();
                for (name, keys, label, action) in [
                    ("Undo", "Ctrl+Z", document.history.undo_label(), Action::Undo),
                    ("Redo", "Ctrl+Y", document.history.redo_label(), Action::Redo),
                ] {
                    let hint = format!("{name}: {} ({keys})", label.unwrap_or("nothing yet"));
                    let button = ui.add_enabled(label.is_some(), egui::Button::new(name));
                    if button.on_hover_text(hint).clicked() {
                        self.actions.push(action);
                    }
                }
            }
            if let Some(document) = &self.document {
                ui.separator();
                ui.strong(&document.project.name);
                let state = match (&document.path, document.history.is_modified()) {
                    (_, true) => "unsaved changes",
                    (None, false) => "not saved yet",
                    (Some(_), false) => "",
                };
                ui.weak(state);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(document) = &self.document
                    && !document.project.warnings.is_empty()
                    && ui
                        .button(format!("{} warnings", document.project.warnings.len()))
                        .on_hover_text("Extraction warnings")
                        .clicked()
                {
                    self.dialog = Some(Dialog::Warnings);
                }
                if let Some(error) = self.audio_error.clone() {
                    if ui.button("Try again").clicked() {
                        self.open_audio();
                    }
                    ui.colored_label(ui.visuals().error_fg_color, format!("No sound: {error}"));
                }
                if let Some(error) = &self.recovery_error {
                    ui.colored_label(ui.visuals().warn_fg_color, "Autosave isn't working")
                        .on_hover_text(error);
                }
                if let Some(exporting) = &self.exporting {
                    exporting.show(ui);
                }
                if let Some(loading) = &self.loading {
                    ui.add(egui::ProgressBar::new(loading.progress).desired_width(140.0));
                    ui.label(format!("Reading {}", loading.name));
                }
            });
        });
        ui.add_space(2.0);
    }

    fn show_welcome(&mut self, ui: &mut Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() * 0.35);
            ui.label(RichText::new("Open a game to hear its music").size(24.0));
            ui.add_space(6.0);
            ui.weak(
                "Choose a Game Boy Advance, Nintendo DS or Super Nintendo ROM, or a Cartwright project, or drop one here.",
            );
            ui.add_space(14.0);
            let button =
                egui::Button::new(RichText::new("Open…").size(16.0)).min_size(egui::vec2(120.0, 34.0));
            if ui.add_enabled(self.loading.is_none(), button).clicked() {
                self.actions.push(Action::OpenDialog);
            }
        });
    }

    fn show_dialog(&mut self, ctx: &egui::Context) {
        let Some(dialog) = self.dialog.take() else { return };
        let mut keep = true;
        let response = egui::Modal::new(egui::Id::unique("dialog")).show(ctx, |ui| {
            ui.set_width(440.0);
            match &dialog {
                Dialog::Error(message) => {
                    ui.heading("That didn't work");
                    ui.add_space(6.0);
                    ui.label(message);
                    ui.add_space(10.0);
                    keep = !ui.button("Close").clicked();
                }
                Dialog::Warnings => {
                    ui.heading("Extraction warnings");
                    ui.add_space(6.0);
                    let warnings = self.document.as_ref().map_or(&[][..], |d| &d.project.warnings);
                    egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                        for warning in warnings {
                            ui.label(warning);
                        }
                    });
                    ui.add_space(10.0);
                    keep = !ui.button("Close").clicked();
                }
                Dialog::Export => {
                    let Some(document) = &self.document else { return keep = false };
                    match self.export.show(ui, &document.project, self.song) {
                        Some(Answer::Export) => {
                            keep = false;
                            let export = self.export.export(&document.project, self.song);
                            self.exporting = export.map(|export| Exporting::start(export, document));
                        }
                        Some(Answer::Cancel) => keep = false,
                        None => {}
                    }
                }
                Dialog::Exported(finished) => keep = finished.show(ui),
                Dialog::Imported(remarks) => {
                    ui.heading("Song imported");
                    ui.add_space(6.0);
                    for remark in remarks {
                        ui.label(remark);
                    }
                    ui.add_space(10.0);
                    keep = !ui.button("Close").clicked();
                }
                Dialog::Recover(found) => {
                    ui.heading("Recover unsaved work?");
                    ui.add_space(6.0);
                    let minutes = found.saved.elapsed().unwrap_or_default().as_secs() / 60;
                    let ago = match minutes {
                        0 => "less than a minute ago".into(),
                        1 => "a minute ago".into(),
                        2..120 => format!("{minutes} minutes ago"),
                        120..2880 => format!("{} hours ago", minutes / 60),
                        _ => format!("{} days ago", minutes / 1440),
                    };
                    ui.label(format!(
                        "Cartwright closed before changes to \"{}\" were saved. They were last copied {ago}.",
                        found.name
                    ));
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui.button("Recover").clicked() {
                            keep = false;
                            self.loading = Some(Loading::start(found.project()));
                            self.recovering = Some(found.clone());
                        }
                        if ui.button("Decide later").clicked() {
                            keep = false;
                        }
                        if ui.button("Delete them").clicked() {
                            keep = false;
                            found.delete();
                        }
                    });
                }
                Dialog::Unsaved(action) => {
                    ui.heading("Save your changes first?");
                    ui.add_space(6.0);
                    ui.label("Changes since the last save will be lost otherwise.");
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui.button("Save").clicked() {
                            keep = false;
                            self.apply(Action::Save, ctx);
                            // Cancelling the file dialog or failing to save stops here.
                            if !self.is_modified() {
                                self.actions.push(action.clone());
                            }
                        }
                        if ui.button("Don't save").clicked() {
                            keep = false;
                            if let Some(document) = &mut self.document {
                                document.history.mark_saved();
                            }
                            self.actions.push(action.clone());
                        }
                        if ui.button("Cancel").clicked() {
                            keep = false;
                        }
                    });
                }
            }
        });
        // Something above may have raised a new dialog, such as a failed save.
        if keep && !response.should_close() && self.dialog.is_none() {
            self.dialog = Some(dialog);
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.update(ctx);
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.draw(ui);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cartwright_formats::testrom::{TestRom, voice};
    use eframe::egui::{Event, PointerButton, Pos2, RawInput, Rect, vec2};

    /// Drives the real interface without a window.
    struct Window {
        ctx: egui::Context,
        app: App,
        texts: Vec<(String, Rect)>,
        modifiers: Modifiers,
        copied: Option<String>,
    }

    impl Window {
        fn new() -> Self {
            let mut rom = TestRom::default();
            let sample = rom.sample(8000, Some(0), &[100; 64]);
            let voices = rom.add(
                &[voice(0, 60, 0, 0, sample, [255, 0, 255, 0]), voice(1, 60, 0, 0, 2, [0, 0, 15, 0])]
                    .concat(),
            );
            let track = rom.add(&[0xBD, 0, 0xBE, 127, 0xFF, 60, 127, 0xB0, 0xFF, 64, 0xB0, 0xB1]);
            rom.song(voices, 0, &[track, track, track]);
            rom.song(voices, 0, &[track, track, track]);
            let path =
                std::env::temp_dir().join(format!("cartwright-ui-{}-{:p}.gba", std::process::id(), &rom));
            std::fs::write(&path, rom.finish()).unwrap();
            let mut app = App::without_audio();
            app.actions.push(Action::Open(path.clone()));
            let mut window = Self {
                ctx: egui::Context::default(),
                app,
                texts: Vec::new(),
                modifiers: Modifiers::NONE,
                copied: None,
            };
            while window.app.document.is_none() {
                window.frame(Vec::new());
                assert!(window.app.dialog.is_none(), "loading failed");
                std::thread::sleep(Duration::from_millis(1));
            }
            std::fs::remove_file(path).unwrap();
            window.settle();
            window
        }

        fn frame(&mut self, mut events: Vec<Event>) {
            events.insert(0, Event::ModifiersChanged(self.modifiers));
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0))),
                events,
                ..Default::default()
            };
            let Self { ctx, app, texts, copied, .. } = self;
            let mut output = ctx.run_ui(input, |ui| {
                app.update(ui.ctx());
                app.draw(ui);
            });
            output.textures_delta.clear();
            for command in &output.platform_output.commands {
                if let egui::OutputCommand::CopyText(text) = command {
                    *copied = Some(text.clone());
                }
            }
            texts.clear();
            for clipped in &output.shapes {
                if let egui::Shape::Text(text) = &clipped.shape {
                    texts.push((text.galley.text().to_owned(), text.visual_bounding_rect()));
                }
            }
        }

        fn settle(&mut self) {
            (0..3).for_each(|_| self.frame(Vec::new()));
        }

        fn shows(&self, text: &str) -> bool {
            self.texts.iter().any(|(t, _)| t.contains(text))
        }

        fn click_at(&mut self, at: Pos2) {
            self.frame(vec![Event::PointerMoved(at)]);
            for pressed in [true, false] {
                let button = PointerButton::Primary;
                self.frame(vec![Event::PointerButton {
                    pos: at,
                    button,
                    pressed,
                    modifiers: Modifiers::NONE,
                }]);
            }
            self.settle();
        }

        fn press(&mut self, key: Key) {
            for pressed in [true, false] {
                let modifiers = Modifiers::NONE;
                self.frame(vec![Event::Key { key, physical_key: None, pressed, repeat: false, modifiers }]);
            }
            self.settle();
        }

        /// Position of a row in the side list.
        fn row(&self, text: &str) -> Rect {
            let listed = |(t, r): &&(String, Rect)| t == text && r.left() < 290.0 && r.top() < 700.0;
            self.texts.iter().find(listed).unwrap_or_else(|| panic!("no row {text:?}")).1
        }

        fn name(&self, id: u32) -> &str {
            &self.app.document.as_ref().unwrap().project.songs[&SongId(id)].name
        }

        fn click(&mut self, text: &str) {
            let found = self.texts.iter().find(|(t, _)| t == text);
            let at = found.unwrap_or_else(|| panic!("no {text:?} among {:?}", self.texts)).1.center();
            self.click_at(at);
        }
    }

    #[test]
    fn browse_mute_and_favourite() {
        let mut window = Window::new();
        assert!(window.shows("TESTGAME") && window.shows("Track 3"));
        window.click("Song 001");
        assert_eq!(window.app.song, Some(SongId(1)));
        window.click("M");
        assert_eq!(window.app.silenced(), 0b001);
        window.click("S");
        assert_eq!(window.app.silenced(), !0b001 | 0b001);
        assert!(!window.app.is_modified());
        let row = window.texts.iter().find(|(t, r)| t == "Song 001" && r.top() < 700.0).unwrap().1;
        window.click_at(Pos2::new(row.left() - 18.0, row.center().y));
        assert!(window.app.document.as_ref().unwrap().project.songs[&SongId(1)].favourite);
        assert!(window.app.is_modified() && window.shows("unsaved changes"));
        window.click("Starred");
        assert!(!window.shows("Song 000"));
    }

    #[test]
    fn edits_count_from_the_next_start() {
        let mut window = Window::new();
        assert!(!window.app.stale);
        window.app.edits.push(PendingEdit::new(SongId(0), "Add note", |song| {
            let note =
                cartwright_core::Note { start: 0, length: 90, key: 72, velocity: 100, instrument: None };
            Some(song.tracks[0].add_notes(vec![note]))
        }));
        window.settle();
        assert!(window.app.stale, "a note drawn under the playhead must be picked up");
    }

    #[test]
    fn export_then_import() {
        let mut window = Window::new();
        let folder = std::env::temp_dir().join(format!("cartwright-ui-export-{}", std::process::id()));
        window.click("Export…");
        assert!(window.shows("WAV audio") && window.shows("No folder chosen yet"));
        window.app.export.folder = Some(folder.clone());
        window.click("All music (2)");
        window.click("WAV audio");
        window.click("MIDI");
        window.click("To bring back into Cartwright");
        window.click("Instruments (SF2)");
        window.click("Export 3 files");
        while !window.shows("Export finished") {
            window.frame(Vec::new());
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(window.shows("3 files saved"));
        window.click("Close");
        assert!(!window.app.is_modified(), "exporting changes nothing");
        window.click("Export…");
        assert!(window.shows("3 files there will be replaced."));
        window.click("Cancel");

        // Our own file comes back the same, as a new song that can be undone.
        let file = folder.join("TESTGAME - Song 001.mid");
        window.app.actions.push(Action::ImportMidi(file));
        window.settle();
        assert!(window.app.dialog.is_none());
        assert_eq!((window.app.song, window.name(2)), (Some(SongId(2)), "Song 001"));
        let songs = &window.app.document.as_ref().unwrap().project.songs;
        assert_eq!(songs[&SongId(2)].tracks[0].notes, songs[&SongId(1)].tracks[0].notes);
        window.app.actions.push(Action::Undo);
        window.settle();
        assert_eq!(window.app.document.as_ref().unwrap().project.songs.len(), 2);

        window.app.actions.push(Action::ImportMidi(folder.join("TESTGAME.sf2")));
        window.settle();
        assert!(window.shows("That didn't work") && window.shows("not a MIDI file"));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn instruments_and_unsaved_changes() {
        let mut window = Window::new();
        window.click("Instruments");
        assert!(window.shows("Sampled 000") && window.shows("Sustain"));
        window.click("Square 001");
        assert_eq!(window.app.instrument, Some(InstrumentId(1)));
        assert!(window.shows("Square wave, 50%"));

        window.app.document.as_mut().unwrap().history.mark_unsaved();
        window.app.actions.push(Action::Open("missing.gba".into()));
        window.settle();
        assert!(window.shows("Save your changes first?"));
        window.click("Cancel");
        assert!(window.app.is_modified() && window.app.loading.is_none());

        window.app.actions.push(Action::Open("missing.gba".into()));
        window.settle();
        window.click("Don't save");
        while window.app.dialog.is_none() {
            window.frame(Vec::new());
        }
        window.settle();
        assert!(window.shows("That didn't work"));
        assert!(window.app.document.is_some(), "a failed open keeps the current project");
    }

    #[test]
    fn renaming_in_the_list() {
        let mut window = Window::new();
        window.press(Key::F2);
        assert!(window.app.browser.rename.is_some());
        // The old name is selected, so typing replaces it. Space must not start playback.
        window.frame(vec![Event::Text("Title theme".into())]);
        window.press(Key::Enter);
        assert_eq!(window.name(0), "Title theme");
        assert!(window.app.is_modified() && window.app.browser.rename.is_none());

        window.press(Key::F2);
        window.frame(vec![Event::Text("Oops".into())]);
        window.press(Key::Escape);
        assert_eq!(window.name(0), "Title theme");

        // Right-click another song, which must not select it.
        let at = window.row("Song 001").center();
        window.frame(vec![Event::PointerMoved(at)]);
        for pressed in [true, false] {
            let button = PointerButton::Secondary;
            window.frame(vec![Event::PointerButton { pos: at, button, pressed, modifiers: Modifiers::NONE }]);
        }
        window.settle();
        window.click("Rename");
        window.frame(vec![Event::Text("Battle".into())]);
        window.app.actions.push(Action::Tab(Tab::Instruments)); // Switching away keeps it.
        window.settle();
        assert_eq!((window.name(1), window.app.song), ("Battle", Some(SongId(0))));

        window.press(Key::F2);
        window.frame(vec![Event::Text("Lead".into())]);
        window.press(Key::Enter);
        let project = &window.app.document.as_ref().unwrap().project;
        assert_eq!(project.instruments[&InstrumentId(0)].name, "Lead");
    }

    #[test]
    fn zooming_the_timeline() {
        let mut window = Window::new();
        let lane = Pos2::new(900.0, 190.0);
        window.frame(vec![Event::PointerMoved(lane)]);
        window.frame(vec![Event::Zoom(3.0)]);
        window.settle();
        assert!(window.app.timeline.zoom > 2.5, "{}", window.app.timeline.zoom);
        assert!(window.app.timeline.visible().0 > 0, "zooms around the pointer");
        window.click("Fit");
        assert_eq!(window.app.timeline.zoom, 1.0);
        window.click("+");
        assert_eq!(window.app.timeline.zoom, 1.5);
        window.app.actions.push(Action::SelectSong(SongId(1)));
        window.settle();
        assert_eq!(window.app.timeline.zoom, 1.0, "each song starts fitted");
    }

    impl Window {
        fn song(&self) -> &Song {
            &self.app.document.as_ref().unwrap().project.songs[&self.app.song.unwrap()]
        }

        /// Start and key of every note in the track being edited.
        fn notes(&self) -> Vec<(u32, u32, u8)> {
            let track = &self.song().tracks[self.app.editor.track];
            track.notes.iter().map(|n| (n.start, n.length, n.key)).collect()
        }

        fn at(&self, tick: u32, key: u8) -> Pos2 {
            self.app.editor.place.unwrap().at(tick, key)
        }

        fn drag(&mut self, from: Pos2, to: Pos2, modifiers: Modifiers) {
            let button = |pos, pressed| {
                let button = PointerButton::Primary;
                Event::PointerButton { pos, button, pressed, modifiers }
            };
            self.modifiers = modifiers;
            self.frame(vec![Event::PointerMoved(from)]);
            self.frame(vec![button(from, true)]);
            for step in 1..=4 {
                self.frame(vec![Event::PointerMoved(from + (to - from) * (step as f32 / 4.0))]);
            }
            self.frame(vec![button(to, false)]);
            self.modifiers = Modifiers::NONE;
            self.settle();
        }

        fn command(&mut self, key: Key) {
            self.modifiers = Modifiers::CTRL | Modifiers::COMMAND;
            let modifiers = self.modifiers;
            self.frame(vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]);
            self.modifiers = Modifiers::NONE;
            self.settle();
        }
    }

    #[test]
    fn editing_notes() {
        let mut window = Window::new();
        window.click("Track 2");
        assert!(window.app.editor.open && window.app.editor.track == 1);
        let original_other = window.song().tracks[0].notes.clone();
        let original = window.notes();
        assert_eq!(original, [(0, 96, 60), (96, 96, 64)]);

        // A click adds a snapped note; dragging sets its length.
        window.click_at(window.at(27, 67));
        assert_eq!(window.notes()[1], (24, 6, 67));
        window.drag(window.at(49, 70), window.at(72, 70), Modifiers::NONE);
        assert_eq!(window.notes()[2], (48, 24, 70));
        assert!(window.app.is_modified() && window.shows("1 selected"));

        // A click quicker than one frame still counts.
        let at = window.at(150, 60);
        let button = |pressed| {
            let button = PointerButton::Primary;
            Event::PointerButton { pos: at, button, pressed, modifiers: Modifiers::NONE }
        };
        window.frame(vec![Event::PointerMoved(at), button(true), button(false)]);
        window.settle();
        assert_eq!(window.notes().last(), Some(&(150, 24, 60)));
        window.command(Key::Z);

        // Move it by its middle, then resize by its edge.
        window.drag(window.at(55, 70), window.at(67, 68), Modifiers::NONE);
        assert_eq!(window.notes()[2], (60, 24, 68));
        let edge = window.at(84, 68) - vec2(2.0, 0.0);
        window.drag(edge, window.at(96, 68), Modifiers::NONE);
        assert_eq!(window.notes()[2], (60, 36, 68));

        // Undo steps back through each, and redo returns.
        window.command(Key::Z);
        assert_eq!(window.notes()[2], (60, 24, 68));
        let undone = (0..3).map(|_| window.command(Key::Z)).count();
        assert_eq!((undone, window.notes()), (3, original.clone()));
        assert!(!window.app.is_modified());
        window.command(Key::Y);
        assert_eq!(window.notes().len(), 3);
        window.command(Key::Z);

        // Ctrl-drag selects with a box; arrows and Delete act on the selection.
        window.drag(window.at(2, 72), window.at(190, 55), Modifiers::CTRL | Modifiers::COMMAND);
        assert_eq!(window.app.editor.selection.len(), 2);
        window.press(Key::ArrowUp);
        assert_eq!(window.notes(), [(0, 96, 61), (96, 96, 65)]);
        window.press(Key::Delete);
        assert!(window.notes().is_empty());
        window.command(Key::Z);
        window.command(Key::Z);
        assert_eq!(window.notes(), original);
        assert_eq!(window.song().tracks[0].notes, original_other, "other tracks are untouched");
    }

    #[test]
    fn picking_notes_one_by_one() {
        let mut window = Window::new();
        window.click("Track 2");
        assert!(window.shows("Ctrl+click notes"));
        let ctrl = Modifiers::CTRL | Modifiers::COMMAND;
        let pick = |window: &mut Window, tick, key| {
            let at = window.at(tick, key);
            window.drag(at, at, ctrl);
            window.app.editor.selection.iter().copied().collect::<Vec<_>>()
        };
        assert_eq!(pick(&mut window, 50, 60), [0]);
        assert_eq!(pick(&mut window, 150, 64), [0, 1]);
        assert_eq!(pick(&mut window, 50, 70), [0, 1], "a miss changes nothing");
        assert_eq!(window.notes(), [(0, 96, 60), (96, 96, 64)], "and adds no note");
        // Dragging one without Ctrl moves them all.
        window.drag(window.at(150, 64), window.at(150, 66), Modifiers::NONE);
        assert_eq!(window.notes(), [(0, 96, 62), (96, 96, 66)]);
        assert_eq!(pick(&mut window, 50, 62), [1], "picking again takes it out");
        window.press(Key::Escape);
        assert!(window.app.editor.selection.is_empty());
    }

    #[test]
    fn scrolling_sideways() {
        let mut window = Window::new();
        window.click("Track 2");
        let bar = window.app.timeline.bar.expect("the bar shows even when all fits");
        assert!(bar.top() > window.app.editor.place.unwrap().lane.bottom() && bar.bottom() < 800.0);
        let wheel = |window: &mut Window, at: Pos2, delta| {
            window.frame(vec![Event::PointerMoved(at)]);
            window.frame(vec![Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta,
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: Modifiers::NONE,
            }]);
            (0..30).for_each(|_| window.frame(Vec::new()));
            window.app.timeline.visible().0
        };
        window.click("+");
        window.click("+");
        window.app.timeline.scroll_to(bar, bar.left());
        // Tilting the wheel, over the notes, the key names and the tracks.
        let notes = window.at(20, 60);
        let places = [notes, Pos2::new(bar.left() - 20.0, notes.y), Pos2::new(900.0, 190.0)];
        let mut last = 0;
        for at in places {
            let now = wheel(&mut window, at, vec2(-1.0, 0.0));
            assert!(now > last, "{now} at {at}");
            last = now;
        }
        assert_eq!(wheel(&mut window, notes, vec2(50.0, 0.0)), 0);
        // The ordinary wheel does it over the bar.
        assert!(wheel(&mut window, bar.center(), vec2(0.0, -1.0)) > 0);
        // Dragging the handle.
        window.app.timeline.scroll_to(bar, bar.left());
        let from = bar.left_center() + vec2(20.0, 0.0);
        window.drag(from, from + vec2(2000.0, 0.0), Modifiers::NONE);
        assert_eq!(window.app.timeline.visible().1, 192, "stops at the end");
    }

    #[test]
    fn copying_velocity_and_deleting() {
        let mut window = Window::new();
        window.click("Track 1");
        window.click_at(window.at(110, 64));
        assert_eq!(window.app.editor.selection, Selection::from([1]));
        window.frame(vec![Event::Copy]);
        let copied = window.copied.clone().expect("nothing copied");
        window.frame(vec![Event::PointerMoved(Pos2::new(5.0, 5.0))]);
        window.frame(vec![Event::Paste(copied)]);
        window.settle();
        assert_eq!(window.notes(), [(0, 96, 60), (0, 96, 64), (96, 96, 64)], "pastes at the playhead");
        window.frame(vec![Event::Paste("some other text".into())]);
        window.settle();
        assert_eq!(window.notes().len(), 3);
        assert!(window.shows("no copied notes"));

        // With nothing selected, the lane changes whatever is dragged over.
        window.press(Key::Escape);
        let lane = window.app.editor.place.unwrap().lane;
        let (left, right) = (window.at(0, 60).x + 1.0, window.at(100, 60).x);
        window.drag(Pos2::new(left, lane.bottom()), Pos2::new(right, lane.bottom()), Modifiers::NONE);
        let velocities = |w: &Window| w.song().tracks[0].notes.iter().map(|n| n.velocity).collect::<Vec<_>>();
        assert_eq!(velocities(&window), [1, 1, 1]);
        window.command(Key::Z);
        assert_eq!(velocities(&window), [127, 127, 127]);

        // Right-click deletes.
        let at = window.at(130, 64);
        window.frame(vec![Event::PointerMoved(at)]);
        for pressed in [true, false] {
            let button = PointerButton::Secondary;
            window.frame(vec![Event::PointerButton { pos: at, button, pressed, modifiers: Modifiers::NONE }]);
        }
        window.settle();
        assert_eq!(window.notes().len(), 2);
    }

    #[test]
    fn pasting_several_notes_at_the_pointer() {
        let mut window = Window::new();
        window.click("Track 1");
        window.drag(window.at(1, 67), window.at(12, 67), Modifiers::NONE);
        window.drag(window.at(12, 70), window.at(24, 70), Modifiers::NONE);
        window.drag(window.at(2, 72), window.at(22, 65), Modifiers::CTRL | Modifiers::COMMAND);
        assert_eq!(window.app.editor.selection.len(), 2);
        let before = window.notes();
        window.frame(vec![Event::Copy]);
        let copied = window.copied.clone().expect("nothing copied");

        // Snapped to where the pointer is, keeping their keys, rhythm and the selection.
        window.frame(vec![Event::PointerMoved(window.at(50, 58))]);
        window.frame(vec![Event::Paste(copied.clone())]);
        window.settle();
        let added: Vec<_> = window.notes().into_iter().filter(|n| !before.contains(n)).collect();
        assert_eq!(added, [(48, 12, 67), (60, 12, 70)]);
        assert_eq!(window.app.editor.selection.len(), 2, "what was pasted is selected, ready to move");

        // Again in the same place would only double them.
        window.frame(vec![Event::Paste(copied.clone())]);
        window.settle();
        assert_eq!(window.notes().len(), before.len() + 2);
        assert!(window.shows("already here"));

        // One step undoes the whole paste.
        window.command(Key::Z);
        assert_eq!(window.notes(), before);

        // Another track of the same song takes them too.
        window.click("Track 3");
        window.frame(vec![Event::PointerMoved(window.at(100, 58))]);
        window.frame(vec![Event::Paste(copied)]);
        window.settle();
        let notes = window.notes();
        assert!(notes.contains(&(96, 12, 67)) && notes.contains(&(108, 12, 70)), "{notes:?}");
    }

    #[test]
    fn drawing_automation() {
        let mut window = Window::new();
        window.click("Track 1");
        window.app.editor.lane = crate::piano_roll::Lane::Param(cartwright_core::Param::Pan);
        window.settle();
        let lane = window.app.editor.place.unwrap().lane;
        let (left, right) = (window.at(48, 60).x + 1.0, window.at(72, 60).x + 1.0);
        window.drag(Pos2::new(left, lane.top()), Pos2::new(right, lane.top()), Modifiers::NONE);
        let track = &window.song().tracks[0];
        let pan = |tick| track.value_at(cartwright_core::Param::Pan, tick).unwrap_or(0);
        assert_eq!([0, 47, 48, 77, 78].map(pan), [0, 0, 63, 63, 0], "only the drawn part changes");

        window.app.editor.lane = crate::piano_roll::Lane::Tempo;
        window.settle();
        window.drag(Pos2::new(left, lane.bottom()), Pos2::new(right, lane.bottom()), Modifiers::NONE);
        let song = window.song();
        assert_eq!(song.tempo_at(60), 20.0);
        assert_eq!(song.tempo_at(0), song.tempo_at(100));
    }

    #[test]
    fn writing_a_new_song() {
        let mut window = Window::new();
        window.click("New");
        assert!(window.app.editor.open && window.app.browser.rename.is_some());
        window.frame(vec![Event::Text("My tune".into())]);
        window.press(Key::Enter);
        assert_eq!((window.app.song, window.name(2)), (Some(SongId(2)), "My tune"));
        assert!(window.song().loops());
        window.click_at(window.at(0, 60));
        assert_eq!(window.notes().len(), 1);
        window.app.actions.push(Action::AddTrack);
        window.settle();
        assert_eq!((window.song().tracks.len(), window.app.editor.track), (2, 1));
        assert!(window.shows("Track 2"));

        window.app.actions.push(Action::CopySong(SongId(0)));
        window.settle();
        window.press(Key::Escape);
        assert_eq!((window.app.song, window.name(3)), (Some(SongId(3)), "Song 000 copy"));
        window.app.actions.push(Action::DeleteTrack(0));
        window.settle();
        assert_eq!((window.song().tracks.len(), window.name(0)), (2, "Song 000"));
        window.app.actions.push(Action::DeleteSong(SongId(3)));
        window.settle();
        assert_eq!(window.app.song, Some(SongId(2)), "moves to a neighbour");
        window.command(Key::Z);
        assert_eq!(window.app.song, Some(SongId(3)), "undo brings it back");
        while window.app.is_modified() {
            window.command(Key::Z);
        }
        assert_eq!(window.app.document.as_ref().unwrap().project.songs.len(), 2);
    }

    #[test]
    fn choosing_instruments_and_tempo() {
        let mut window = Window::new();
        window.click("Track 1");
        // The button in the piano roll, not the label beside the track.
        let button =
            window.texts.iter().rfind(|(t, r)| t == "Sampled 000" && r.left() < 520.0 && r.top() > 300.0);
        let at = button.unwrap_or_else(|| panic!("no instrument button")).1.center();
        window.click_at(at);
        assert!(window.shows("Whole track") && window.shows("this song's set"));
        window.click("Square 001");
        assert_eq!(window.song().tracks[0].instrument_at(0), Some(InstrumentId(1)));
        assert_eq!(window.song().tracks[0].programs[0].program, 1);
        assert!(!window.shows("Whole track"), "closes once chosen");

        let before = window.song().tempo[0].bpm;
        let tempo = window.texts.iter().find(|(t, _)| t.contains(" BPM")).unwrap().1.center();
        window.drag(tempo, tempo + vec2(40.0, 0.0), Modifiers::NONE);
        assert!(window.song().tempo[0].bpm > before + 5.0, "{}", window.song().tempo[0].bpm);
        window.command(Key::Z);
        assert_eq!(window.song().tempo[0].bpm, before, "one drag is one undo");
    }
}
