//! Nintendo's standard GBA sound driver: MusicPlayer2000, "MP2K", "M4A" or "Sappy".

mod detect;
mod sequence;
mod voices;

use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use cartwright_core::{BankId, Category, DriverProfile, Param, ParamSpec, Project, Song, SongId, SongOrigin};

use crate::parsed::{self, ParsedTrack};
use crate::rom::Reader;
use crate::{Candidate, Progress, RomImage, SoundDriver, System};
use voices::VoiceLoader;

pub(crate) const MAX_TRACKS: u8 = 16;
/// Tempo the driver starts every song with.
const DEFAULT_BPM: f64 = 150.0;
/// GBA screen refresh, which paces the driver.
const FRAME_RATE: f64 = 16_777_216.0 / 280_896.0;

pub struct Mp2k;

#[derive(Clone, Debug)]
struct SongHeader {
    address: u32,
    priority: u8,
    reverb: u8,
    voices: u32,
    tracks: Vec<u32>,
}

impl SongHeader {
    /// `None` if this can't be a song header. Songs without tracks are valid
    /// placeholders and come back with an empty track list.
    fn read(rom: Reader, at: u32) -> Option<Self> {
        let [count, _blocks, priority, reverb] = rom.array(at)?;
        if !at.is_multiple_of(4) || count > MAX_TRACKS {
            return None;
        }
        if count == 0 {
            return Some(Self { address: at, priority, reverb, voices: 0, tracks: Vec::new() });
        }
        let voices = rom.gba_pointer(at + 4)?;
        let tracks: Option<Vec<u32>> = (0..u32::from(count))
            .map(|i| {
                let start = rom.gba_pointer(at + 8 + i * 4)?;
                // Every track opens with a command, never with an argument.
                (rom.u8(start)? >= 0x80).then_some(start)
            })
            .collect();
        voices.is_multiple_of(4).then_some(Self { address: at, priority, reverb, voices, tracks: tracks? })
    }
}

impl SoundDriver for Mp2k {
    fn id(&self) -> &'static str {
        "mp2k"
    }

    fn name(&self) -> &'static str {
        "Nintendo MP2K (M4A / Sappy)"
    }

    fn system(&self) -> System {
        System::Gba
    }

    fn detect(&self, rom: &RomImage) -> Vec<Candidate> {
        detect::song_tables(Reader(&rom.data))
    }

    fn candidate_at(&self, rom: &RomImage, offset: u32) -> Result<Candidate> {
        detect::song_table_at(Reader(&rom.data), offset)
            .with_context(|| format!("there is no MP2K song table at offset {offset:#x}"))
    }

    fn extract(
        &self,
        image: &RomImage,
        candidate: &Candidate,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Project> {
        let rom = Reader(&image.data);
        let mut warnings = Vec::new();
        let entries = detect::read_table(rom, candidate.offset);
        ensure!(entries.iter().any(Option::is_some), "the song table is empty");

        // Sequences come first: which keys they use decides how drum kits are read.
        let mut voices = VoiceLoader::new(rom);
        let mut found: Vec<(SongId, u16, SongHeader, Vec<ParsedTrack>)> = Vec::new();
        for (index, entry) in entries.iter().enumerate() {
            progress(Progress { done: index, total: entries.len() });
            let Some((header, player)) = entry else { continue };
            let tracks: Vec<_> = header.tracks.iter().map(|at| sequence::parse(rom, *at)).collect();
            for (i, track) in tracks.iter().enumerate() {
                warnings.extend(track.warnings.iter().map(|w| format!("Song {index}, track {}: {w}", i + 1)));
            }
            if !tracks.is_empty() {
                voices.add_bank(header.voices);
                for note in tracks.iter().flat_map(|t| &t.notes) {
                    if let Some(program) = note.program {
                        voices.mark_used(header.voices, program, note.key);
                    }
                }
                // A program selected but never played still belongs to the song.
                for (_, program) in tracks.iter().flat_map(|t| &t.programs) {
                    voices.mark_selected(header.voices, *program);
                }
            }
            found.push((SongId(index as u32), *player, header.clone(), tracks));
        }

        let loaded = voices.load(&mut warnings);
        let mut songs: BTreeMap<SongId, Song> = found
            .into_iter()
            .map(|(id, player, header, tracks)| {
                let bank = loaded.bank_ids.get(&header.voices).copied().filter(|_| !tracks.is_empty());
                let programs = bank.and_then(|b| loaded.banks.get(&b)).map(|b| &b.programs);
                (id, build_song(id, player, &header, tracks, bank, programs))
            })
            .collect();
        parsed::settle_categories(&mut songs);

        progress(Progress { done: entries.len(), total: entries.len() });
        Ok(Project {
            name: if image.title.is_empty() { "Untitled".into() } else { image.title.clone() },
            source: Some(image.source_info(candidate.offset)),
            driver: profile(self, detect::sound_mode(rom)),
            songs,
            instruments: loaded.instruments,
            banks: loaded.banks,
            samples: loaded.samples,
            warnings,
        })
    }
}

fn build_song(
    id: SongId,
    player: u16,
    header: &SongHeader,
    parsed: Vec<ParsedTrack>,
    bank: Option<BankId>,
    programs: Option<&BTreeMap<u16, cartwright_core::InstrumentId>>,
) -> Song {
    let mut song = Song {
        name: format!("Song {:03}", id.0),
        category: Category::Music,
        favourite: false,
        ticks_per_quarter: 24,
        tempo: parsed::tempo(&parsed, DEFAULT_BPM),
        tracks: parsed::tracks(parsed, programs),
        bank,
        reverb: (header.reverb & 0x80 != 0).then_some(header.reverb & 0x7F),
        volume: 127,
        priority: header.priority,
        origin: Some(SongOrigin { index: id.0, address: header.address, player }),
    };
    song.category = parsed::guess_category(&song);
    song
}

fn profile(driver: &Mp2k, mode: detect::SoundMode) -> DriverProfile {
    let spec = |param, min, max, default| ParamSpec { param, min, max, default };
    DriverProfile {
        id: driver.id().into(),
        name: driver.name().into(),
        ticks_per_quarter: 24,
        max_tracks: MAX_TRACKS.into(),
        max_sample_voices: mode.voices.into(),
        max_pulse_voices: 0,
        max_noise_voices: 1,
        mix_rate: mode.mix_rate,
        frame_rate: FRAME_RATE,
        master_volume: f32::from(mode.volume + 1) / 16.0,
        default_reverb: mode.reverb,
        snes: None,
        params: vec![
            spec(Param::Volume, 0, 127, 0),
            spec(Param::Pan, -64, 63, 0),
            spec(Param::PitchBend, -64, 63, 0),
            spec(Param::BendRange, 0, 127, 2),
            spec(Param::Tune, -64, 63, 0),
            spec(Param::KeyShift, -128, 127, 0),
            spec(Param::LfoSpeed, 0, 127, 22),
            spec(Param::LfoDelay, 0, 127, 0),
            spec(Param::ModDepth, 0, 127, 0),
            spec(Param::ModType, 0, 2, 0),
            spec(Param::EchoVolume, 0, 255, 0),
            spec(Param::EchoLength, 0, 255, 0),
            spec(Param::Priority, 0, 127, 0),
        ],
    }
}
