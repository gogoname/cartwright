//! The selected instrument: its sounds, and a keyboard to try it.

use cartwright_core::{Envelope, Project, Source, Zone};
use eframe::egui::{self, Grid, RichText, ScrollArea, TextEdit, TextStyle, Ui};

use crate::app::{Action, App};
use crate::browser::{instrument_kind, song_instruments};
use crate::widgets::{TYPING_KEYS, key_name, keyboard, waveform};

const VELOCITY: u8 = 100;

pub struct Playing {
    /// Keys sounding because of the mouse or the typing keys.
    pub mouse: Option<u8>,
    pub typed: Vec<(egui::Key, u8)>,
    /// First key of the octave the typing keys play.
    pub octave: u8,
}

impl Default for Playing {
    fn default() -> Self {
        Self { mouse: None, typed: Vec::new(), octave: 60 }
    }
}

impl App {
    /// Silences hand-played notes, e.g. when the keyboard leaves the screen.
    pub fn release_keys(&mut self) {
        let keys: Vec<u8> = self
            .playing
            .mouse
            .take()
            .into_iter()
            .chain(self.playing.typed.drain(..).map(|(_, k)| k))
            .chain(self.editor.sounding.take())
            .collect();
        if let Some(player) = &mut self.player {
            keys.into_iter().for_each(|key| player.note_off(key));
        }
    }

    pub fn show_instrument(&mut self, ui: &mut Ui) {
        let Some(document) = &self.document else { return };
        let Some(id) = self.instrument else {
            ui.centered_and_justified(|ui| ui.weak("Choose an instrument on the left."));
            return;
        };
        let kind = instrument_kind(&document.project, id);
        let Some(instrument) = document.project.instruments.get(&id) else { return };

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let mut name = instrument.name.clone();
            let edit = TextEdit::singleline(&mut name).font(TextStyle::Heading).desired_width(360.0);
            if ui.add(edit).on_hover_text("Click to rename").changed() {
                self.actions.push(Action::NameInstrument(id, name));
            }
            ui.weak(kind);
        });
        ui.add_space(8.0);

        let available = |key: u8| instrument.zone(key, VELOCITY).is_some();
        let (mouse, typed) = (self.playing.mouse, self.playing.typed.clone());
        let held = |key: u8| mouse == Some(key) || typed.iter().any(|(_, k)| *k == key);
        let output = keyboard(ui, available, held);
        output.response.on_hover_text_at_pointer(
            "Click to play. The typing keys A to K also play; Z and X change octave",
        );
        ui.weak(format!("Typing keys start at {}", key_name(self.playing.octave)));

        // Mouse: follow the pointer from key to key while pressed.
        if output.pressed != mouse
            && let Some(player) = &mut self.player
        {
            if let Some(key) = mouse {
                player.note_off(key);
            }
            if let Some(key) = output.pressed {
                player.note_on(&document.bank, id, key, VELOCITY);
                self.last_key = key;
            }
            self.playing.mouse = output.pressed;
        }
        if !ui.ctx().egui_wants_keyboard_input()
            && let Some(player) = &mut self.player
        {
            ui.input(|input| {
                if input.modifiers.any() {
                    return;
                }
                if input.key_pressed(egui::Key::Z) {
                    self.playing.octave = self.playing.octave.saturating_sub(12).max(24);
                }
                if input.key_pressed(egui::Key::X) {
                    self.playing.octave = (self.playing.octave + 12).min(96);
                }
                for (typed, offset) in TYPING_KEYS {
                    if input.key_pressed(typed) && !self.playing.typed.iter().any(|(t, _)| *t == typed) {
                        let key = self.playing.octave + offset;
                        player.note_on(&document.bank, id, key, VELOCITY);
                        self.playing.typed.push((typed, key));
                        self.last_key = key;
                    }
                }
            });
        }
        // Releases are checked by state, so none is missed if focus moves away.
        let released: Vec<_> = ui.input(|input| {
            self.playing
                .typed
                .extract_if(.., |(typed, _)| !input.key_down(*typed) || !input.focused)
                .collect()
        });
        if let Some(player) = &mut self.player {
            released.into_iter().for_each(|(_, key)| player.note_off(key));
        }

        ui.add_space(12.0);
        ScrollArea::vertical().id_salt("zones").auto_shrink(false).show(ui, |ui| {
            let zone = instrument.zone(self.last_key, VELOCITY).or(instrument.zones.first());
            if let Some(zone) = zone {
                show_zone(ui, &document.project, zone);
            }
            if instrument.zones.len() > 1 {
                ui.add_space(12.0);
                ui.strong(format!("All {} sounds", instrument.zones.len()));
                Grid::new("zones").striped(true).spacing([18.0, 4.0]).show(ui, |ui| {
                    for zone in &instrument.zones {
                        if ui.button(key_range(zone)).on_hover_text("Show this sound").clicked() {
                            self.last_key = zone.key_low;
                        }
                        ui.label(source_name(&document.project, zone));
                        ui.end_row();
                    }
                });
            }
            ui.add_space(12.0);
            let users: Vec<&str> = document
                .project
                .songs
                .values()
                .filter(|song| song_instruments(song).contains(&id))
                .map(|song| song.name.as_str())
                .collect();
            if users.is_empty() {
                ui.weak("No song uses this instrument.");
            } else {
                egui::CollapsingHeader::new(format!("Used in {} songs", users.len()))
                    .id_salt("users")
                    .show(ui, |ui| ui.label(users.join(", ")));
            }
        });
    }
}

fn key_range(zone: &Zone) -> String {
    if zone.key_low == zone.key_high {
        key_name(zone.key_low)
    } else {
        format!("{} to {}", key_name(zone.key_low), key_name(zone.key_high))
    }
}

fn source_name(project: &Project, zone: &Zone) -> String {
    match &zone.source {
        Source::Sample { sample, .. } => {
            project.samples.get(sample).map_or("Missing sample".into(), |s| s.name.clone())
        }
        Source::Square { duty, .. } => {
            format!("Square wave, {}", ["12.5%", "25%", "50%", "75%"][usize::from(*duty & 3)])
        }
        Source::Pulse { eighths } => format!("Pulse wave, {}%", f32::from(*eighths) * 12.5),
        Source::Wave { .. } => "Custom wave".into(),
        Source::Noise { short: true } => "Metallic noise".into(),
        Source::Noise { short: false } => "Noise".into(),
        Source::Hiss { speed } => format!("Noise, speed {speed}"),
    }
}

fn show_zone(ui: &mut Ui, project: &Project, zone: &Zone) {
    ui.horizontal(|ui| {
        ui.strong(source_name(project, zone));
        ui.weak(key_range(zone));
    });
    match &zone.source {
        Source::Sample { sample, fixed_rate, .. } => {
            if let Some(sample) = project.samples.get(sample) {
                waveform(ui, &sample.pcm, sample.loop_start);
                let seconds = sample.pcm.len() as f64 / sample.rate.max(1.0);
                let pitch = if *fixed_rate { "same pitch on every key" } else { "follows the keyboard" };
                ui.weak(format!(
                    "{:.0} Hz, {seconds:.2} s at {}, {pitch}",
                    sample.rate,
                    key_name(zone.root_key.unwrap_or(sample.root_key))
                ));
            }
        }
        Source::Wave { steps } => {
            // Stretch each step so the shape reads as a staircase.
            let level = |nibble: u8| (i16::from(nibble) * 2 - 15) * 2000;
            let shape: Vec<i16> =
                steps.iter().flat_map(|b| [b >> 4, b & 15]).flat_map(|n| [level(n); 8]).collect();
            waveform(ui, &shape.into(), None);
        }
        Source::Square { .. } | Source::Pulse { .. } | Source::Noise { .. } | Source::Hiss { .. } => {}
    }
    ui.add_space(6.0);
    let plain = ["Attack", "Decay", "Sustain", "Release"];
    let (names, values, note) = match zone.envelope {
        Envelope::Mp2k { attack, decay, sustain, release } => (
            plain,
            [attack, decay, sustain, release],
            "0 to 255. Higher is a faster attack, but a slower decay and release",
        ),
        Envelope::Psg { attack, decay, sustain, release } => {
            (plain, [attack, decay, sustain, release], "0 to 15. Higher is slower; sustain is a volume")
        }
        Envelope::Nitro { attack, decay, sustain, release } => (
            plain,
            [attack, decay, sustain, release],
            "0 to 127. Higher is faster; sustain is a volume. A release of 255 lets the sound play to its end",
        ),
        Envelope::Snes { adsr1, adsr2, .. } if adsr1 & 0x80 != 0 => (
            ["Attack", "Decay", "Sustain", "Fade"],
            [adsr1 & 15, adsr1 >> 4 & 7, adsr2 >> 5, adsr2 & 31],
            "Higher is faster; sustain is a volume, 0 to 7. The fade goes on for as long as the note is held",
        ),
        Envelope::Snes { gain, .. } => (
            ["Gain", "", "", ""],
            [gain, 0, 0, 0],
            "Below 128 this is a steady volume; above, a rise or fall",
        ),
    };
    ui.horizontal(|ui| {
        for (name, value) in names.into_iter().zip(values).filter(|(name, _)| !name.is_empty()) {
            ui.weak(name);
            ui.label(RichText::new(value.to_string()).monospace());
            ui.add_space(8.0);
        }
    })
    .response
    .on_hover_text(note);
}
