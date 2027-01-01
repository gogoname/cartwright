//! The list of songs or instruments on the left.

use cartwright_core::{Category, InstrumentId, Project, Song, SongId, Source};
use eframe::egui::text::CCursorRange;
use eframe::egui::{self, Align, Layout, Response, RichText, ScrollArea, TextEdit, Ui};

use crate::app::{Action, App, Tab};
use crate::export::Choice;
use crate::widgets::{Icon, clock, icon_button};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    Music,
    Effects,
    Favourites,
    All,
}

/// Empty in the game itself, as opposed to a song the user has just started.
fn blank(song: &Song) -> bool {
    song.note_count() == 0 && song.origin.is_some()
}

impl Filter {
    fn accepts(self, song: &Song) -> bool {
        match self {
            // Blank table entries are only worth seeing when asked for.
            Filter::Music => song.category == Category::Music && !blank(song),
            Filter::Effects => song.category == Category::SoundEffect && !blank(song),
            Filter::Favourites => song.favourite,
            Filter::All => true,
        }
    }
}

/// Something in the list that can be renamed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Item {
    Song(SongId),
    Instrument(InstrumentId),
}

pub struct Rename {
    pub item: Item,
    pub text: String,
    /// The text box hasn't been shown yet.
    fresh: bool,
    drawn: bool,
}

impl Rename {
    pub fn new(item: Item, text: String) -> Self {
        Self { item, text, fresh: true, drawn: false }
    }
}

pub struct Browser {
    pub filter: Filter,
    pub song_search: String,
    pub instrument_search: String,
    pub only_song_instruments: bool,
    pub rename: Option<Rename>,
    /// Row to bring into view next frame.
    scroll_to: Option<usize>,
}

impl Default for Browser {
    fn default() -> Self {
        Self {
            filter: Filter::Music,
            song_search: String::new(),
            instrument_search: String::new(),
            only_song_instruments: false,
            rename: None,
            scroll_to: None,
        }
    }
}

pub fn instrument_kind(project: &Project, id: InstrumentId) -> &'static str {
    let Some(instrument) = project.instruments.get(&id) else { return "" };
    match instrument.zones.as_slice() {
        [] => "empty",
        [zone] => match zone.source {
            Source::Sample { .. } => "sample",
            Source::Square { .. } => "square",
            Source::Pulse { .. } => "pulse",
            Source::Wave { .. } => "wave",
            Source::Noise { .. } | Source::Hiss { .. } => "noise",
        },
        _ if instrument.is_drum_kit() => "drums",
        _ => "multi-sample",
    }
}

/// Every instrument a song uses, in order of first appearance by track.
pub fn song_instruments(song: &Song) -> Vec<InstrumentId> {
    let mut found = Vec::new();
    for track in &song.tracks {
        let programs = track.programs.iter().filter_map(|p| p.instrument);
        for id in programs.chain(track.notes.iter().filter_map(|n| n.instrument)) {
            if !found.contains(&id) {
                found.push(id);
            }
        }
    }
    found
}

impl Browser {
    /// Drops whatever filter hides an item, so it can be renamed in place.
    pub fn reveal(&mut self, project: &Project, item: Item) {
        match item {
            Item::Song(id) => {
                self.song_search.clear();
                if !project.songs.get(&id).is_some_and(|song| self.filter.accepts(song)) {
                    self.filter = Filter::All;
                }
            }
            Item::Instrument(_) => {
                self.instrument_search.clear();
                self.only_song_instruments = false;
            }
        }
    }

    fn scroll_area(&mut self, id: &str, row: f32) -> ScrollArea {
        let area = ScrollArea::vertical().id_salt(id).auto_shrink(false);
        match self.scroll_to.take() {
            // Leave a few rows above for context.
            Some(index) => area.vertical_scroll_offset(index.saturating_sub(4) as f32 * row),
            None => area,
        }
    }

    /// Call after drawing the list, with the row being renamed if it's listed.
    fn after_list(&mut self, index: Option<usize>, actions: &mut Vec<Action>) {
        let Some(rename) = &mut self.rename else { return };
        if !std::mem::take(&mut rename.drawn) {
            match index {
                Some(index) if rename.fresh => self.scroll_to = Some(index),
                // Scrolled or filtered away: keep what was typed.
                _ => actions.push(Action::Rename(rename.item, rename.text.clone())),
            }
        }
    }
}

/// A row's name, or a text box while it's being renamed.
fn name_cell(
    ui: &mut Ui,
    row: f32,
    (item, name, selected): (Item, &str, bool),
    rename: &mut Option<Rename>,
    actions: &mut Vec<Action>,
) -> Option<Response> {
    let size = egui::vec2(ui.available_width(), row);
    ui.allocate_ui_with_layout(size, Layout::top_down_justified(Align::Min), |ui| {
        let Some(editing) = rename.as_mut().filter(|r| r.item == item) else {
            let response = ui.add(egui::Button::selectable(selected, name).truncate());
            response.context_menu(|ui| {
                if let Item::Song(id) = item
                    && ui.button("Play").clicked()
                {
                    actions.push(Action::PlaySong(id));
                }
                if ui.add(egui::Button::new("Rename").shortcut_text("F2")).clicked() {
                    actions.push(Action::StartRename(item));
                }
                if let Item::Song(id) = item {
                    if ui.button("Make a copy").clicked() {
                        actions.push(Action::CopySong(id));
                    }
                    if ui.button("Export…").clicked() {
                        actions.push(Action::SelectSong(id));
                        actions.push(Action::ExportDialog(Some(Choice::Current)));
                    }
                    if ui.button("Delete").clicked() {
                        actions.push(Action::DeleteSong(id));
                    }
                }
            });
            return Some(response);
        };
        editing.drawn = true;
        let mut output = TextEdit::singleline(&mut editing.text).id_salt("rename").show(ui);
        if std::mem::take(&mut editing.fresh) {
            output.response.request_focus();
            let all = CCursorRange::select_all_str(&editing.text);
            output.state.cursor.set_char_range(Some(all));
            output.state.store(ui.ctx(), output.response.id);
        } else if output.response.lost_focus() {
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                *rename = None;
            } else {
                actions.push(Action::Rename(item, editing.text.clone()));
            }
        }
        None
    })
    .inner
}

impl App {
    pub fn show_browser(&mut self, ui: &mut Ui) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            for (tab, name) in [(Tab::Songs, "Songs"), (Tab::Instruments, "Instruments")] {
                if ui.selectable_label(self.tab == tab, name).clicked() {
                    self.actions.push(Action::Tab(tab));
                }
            }
        });
        ui.separator();
        match self.tab {
            Tab::Songs => self.show_song_list(ui),
            Tab::Instruments => self.show_instrument_list(ui),
        }
    }

    fn show_song_list(&mut self, ui: &mut Ui) {
        let Some(document) = &self.document else { return };
        ui.add(
            TextEdit::singleline(&mut self.browser.song_search)
                .hint_text("Search")
                .desired_width(f32::INFINITY),
        );
        ui.horizontal(|ui| {
            for (filter, name) in [
                (Filter::Music, "Music"),
                (Filter::Effects, "Effects"),
                (Filter::Favourites, "Starred"),
                (Filter::All, "All"),
            ] {
                ui.selectable_value(&mut self.browser.filter, filter, name);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("New").on_hover_text("Write a new song with this game's instruments").clicked() {
                    self.actions.push(Action::NewSong);
                }
            });
        });
        ui.add_space(4.0);

        let search = self.browser.song_search.trim().to_lowercase();
        let songs: Vec<(SongId, &Song)> = document
            .project
            .songs
            .iter()
            .filter(|(_, song)| self.browser.filter.accepts(song))
            .filter(|(id, song)| {
                search.is_empty() || song.name.to_lowercase().contains(&search) || id.0.to_string() == search
            })
            .map(|(id, song)| (*id, song))
            .collect();
        if songs.is_empty() {
            ui.weak(match self.browser.filter {
                Filter::Favourites if search.is_empty() => "Star a song to find it here.",
                _ => "No songs match.",
            });
            return;
        }
        let row = ui.spacing().interact_size.y;
        let area = self.browser.scroll_area("songs", row + ui.spacing().item_spacing.y);
        area.show_rows(ui, row, songs.len(), |ui, range| {
            for (id, song) in &songs[range] {
                ui.horizontal(|ui| {
                    let star = Icon::Star { filled: song.favourite };
                    if icon_button(ui, star, "Favourite", egui::vec2(16.0, row), false).clicked() {
                        self.actions.push(Action::ToggleFavourite(*id));
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.weak(clock(song.duration()));
                        let cell = (Item::Song(*id), song.name.as_str(), self.song == Some(*id));
                        let (rename, actions) = (&mut self.browser.rename, &mut self.actions);
                        let Some(response) = name_cell(ui, row, cell, rename, actions) else { return };
                        if response.double_clicked() {
                            self.actions.push(Action::PlaySong(*id));
                        } else if response.clicked() {
                            self.actions.push(Action::SelectSong(*id));
                        }
                        response.on_hover_text("Double-click to play, right-click for more");
                    });
                });
            }
        });
        let renaming = self.browser.rename.as_ref().map(|r| r.item);
        let index = songs.iter().position(|row| renaming == Some(Item::Song(row.0)));
        self.browser.after_list(index, &mut self.actions);
    }

    fn show_instrument_list(&mut self, ui: &mut Ui) {
        let Some(document) = &self.document else { return };
        ui.add(
            TextEdit::singleline(&mut self.browser.instrument_search)
                .hint_text("Search name or type")
                .desired_width(f32::INFINITY),
        );
        let song = self.song.and_then(|id| document.project.songs.get(&id));
        ui.add_enabled(
            song.is_some(),
            egui::Checkbox::new(&mut self.browser.only_song_instruments, "Only the selected song's"),
        );
        ui.add_space(4.0);

        let search = self.browser.instrument_search.trim().to_lowercase();
        let used = song.filter(|_| self.browser.only_song_instruments).map(song_instruments);
        let instruments: Vec<(InstrumentId, &str, &str)> = document
            .project
            .instruments
            .iter()
            .filter(|(id, _)| used.as_ref().is_none_or(|used| used.contains(id)))
            .map(|(id, i)| (*id, i.name.as_str(), instrument_kind(&document.project, *id)))
            .filter(|(_, name, kind)| {
                search.is_empty() || name.to_lowercase().contains(&search) || kind.contains(&search)
            })
            .collect();
        if instruments.is_empty() {
            ui.weak("No instruments match.");
            return;
        }
        let row = ui.spacing().interact_size.y;
        let area = self.browser.scroll_area("instruments", row + ui.spacing().item_spacing.y);
        area.show_rows(ui, row, instruments.len(), |ui, range| {
            for (id, name, kind) in &instruments[range] {
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(*kind).weak().small());
                        let cell = (Item::Instrument(*id), *name, self.instrument == Some(*id));
                        let (rename, actions) = (&mut self.browser.rename, &mut self.actions);
                        let Some(response) = name_cell(ui, row, cell, rename, actions) else { return };
                        if response.clicked() {
                            self.actions.push(Action::SelectInstrument(*id));
                        }
                    });
                });
            }
        });
        let renaming = self.browser.rename.as_ref().map(|r| r.item);
        let index = instruments.iter().position(|row| renaming == Some(Item::Instrument(row.0)));
        self.browser.after_list(index, &mut self.actions);
    }
}
