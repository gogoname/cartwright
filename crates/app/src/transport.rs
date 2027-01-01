//! The playback bar along the bottom.

use cartwright_engine::Mode;
use eframe::egui::{self, Align, Layout, RichText, Ui, vec2};

use crate::app::{Action, App};
use crate::widgets::{Icon, clock, icon_button};

impl App {
    pub fn show_transport(&mut self, ui: &mut Ui) {
        let song = self.document.as_ref().zip(self.song).and_then(|(d, id)| d.project.songs.get(&id));
        let ready = self.player.is_some() && song.is_some_and(|s| s.note_count() > 0);
        let playing = self.wants_play;
        ui.horizontal_centered(|ui| {
            ui.add_enabled_ui(ready, |ui| {
                let size = vec2(34.0, 28.0);
                if icon_button(ui, Icon::Start, "Back to the start (Home)", size, true).clicked() {
                    self.actions.push(Action::Seek(0));
                }
                let (icon, name) =
                    if playing { (Icon::Pause, "Pause (Space)") } else { (Icon::Play, "Play (Space)") };
                if icon_button(ui, icon, name, size, true).clicked() {
                    self.actions.push(Action::TogglePlay);
                }
            });
            if let Some(song) = song {
                // Follow the longest track, since each may loop on its own.
                let tick = self.player.as_ref().map_or(0, |p| p.tick());
                let longest = song.tracks.iter().max_by_key(|t| t.end);
                let at = longest.map_or(0.0, |t| song.seconds_at(t.position(tick)));
                ui.label(RichText::new(format!("{} / {}", clock(at), clock(song.duration()))).monospace());
                ui.add_space(6.0);
                ui.add(egui::Label::new(RichText::new(&song.name).strong()).truncate());
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let slider = egui::Slider::new(&mut self.volume, 0.0..=1.0).show_value(false);
                if ui.add(slider).on_hover_text(format!("Volume {:.0}%", self.volume * 100.0)).changed() {
                    self.actions.push(Action::UpdateVolume);
                }
                ui.weak("Volume");
                ui.add_space(12.0);
                let before = self.mode;
                ui.selectable_value(&mut self.mode, Mode::Clean, "Clean")
                    .on_hover_text("Full quality, without the console's limits");
                ui.selectable_value(&mut self.mode, Mode::Faithful, "Faithful")
                    .on_hover_text("Sounds like the original console");
                if self.mode != before {
                    self.actions.push(Action::Reload);
                }
            });
        });
    }
}
