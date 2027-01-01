//! The list of songs on the left.

use cartwright_core::{Category, Song, SongId};
use eframe::egui::{self, Align, Layout, Response, ScrollArea, TextEdit, Ui};

use crate::app::{Action, App};
use crate::widgets::{Icon, clock, icon_button};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    Music,
    Effects,
    Favourites,
    All,
}

impl Filter {
    fn accepts(self, song: &Song) -> bool {
        match self {
            // Blank table entries are only worth seeing when asked for.
            Filter::Music => song.category == Category::Music && song.note_count() > 0,
            Filter::Effects => song.category == Category::SoundEffect && song.note_count() > 0,
            Filter::Favourites => song.favourite,
            Filter::All => true,
        }
    }
}

pub struct Browser {
    pub filter: Filter,
    pub song_search: String,
}

impl Default for Browser {
    fn default() -> Self {
        Self { filter: Filter::Music, song_search: String::new() }
    }
}

/// A row's name, filling what is left of the row.
fn name_cell(ui: &mut Ui, row: f32, name: &str, selected: bool) -> Response {
    let size = egui::vec2(ui.available_width(), row);
    ui.allocate_ui_with_layout(size, Layout::top_down_justified(Align::Min), |ui| {
        ui.add(egui::Button::selectable(selected, name).truncate())
    })
    .inner
}

impl App {
    pub fn show_browser(&mut self, ui: &mut Ui) {
        ui.add_space(6.0);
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
        let area = ScrollArea::vertical().id_salt("songs").auto_shrink(false);
        area.show_rows(ui, row, songs.len(), |ui, range| {
            for (id, song) in &songs[range] {
                ui.horizontal(|ui| {
                    let star = Icon::Star { filled: song.favourite };
                    if icon_button(ui, star, "Favourite", egui::vec2(16.0, row), false).clicked() {
                        self.actions.push(Action::ToggleFavourite(*id));
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.weak(clock(song.duration()));
                        let response = name_cell(ui, row, &song.name, self.song == Some(*id));
                        if response.double_clicked() {
                            self.actions.push(Action::PlaySong(*id));
                        } else if response.clicked() {
                            self.actions.push(Action::SelectSong(*id));
                        }
                        response.on_hover_text("Double-click to play");
                    });
                });
            }
        });
    }
}
