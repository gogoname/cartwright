//! Nintendo's standard DS sound driver, "Nitro", and its SDAT archives.

mod archive;
mod sequence;

use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use cartwright_core::{Category, DriverProfile, Param, ParamSpec, Project, Song, SongId, SongOrigin};

use crate::parsed;
use crate::rom::Reader;
use crate::{Candidate, Progress, RomImage, SoundDriver, System};
use archive::{Archive, Kind, Start};

/// The driver's clock, which steps songs and envelopes.
const FRAME_RATE: f64 = 33_513_982.0 / (64.0 * 2728.0);
const OUTPUT_RATE: u32 = 32_728;
/// Songs inside sequence archives are numbered from here, a block for each archive.
const ARCHIVE_IDS: u32 = 10_000;

pub struct Sdat;

impl SoundDriver for Sdat {
    fn id(&self) -> &'static str {
        "nitro"
    }

    fn name(&self) -> &'static str {
        "Nintendo DS standard (SDAT)"
    }

    fn system(&self) -> System {
        System::Nds
    }

    fn detect(&self, rom: &RomImage) -> Vec<Candidate> {
        // Files are aligned, and looking through everything also finds archives
        // packed inside other files.
        let mut found: Vec<Candidate> = rom
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, word)| *word == b"SDAT")
            .filter_map(|(i, _)| self.candidate_at(rom, i as u32 * 4).ok())
            .collect();
        // Games sometimes leave an older version behind. The fullest is in use.
        found.sort_by_key(|c| std::cmp::Reverse(c.songs));
        for candidate in found.iter_mut().skip(1) {
            candidate.confidence = 0.5;
        }
        found
    }

    fn candidate_at(&self, rom: &RomImage, offset: u32) -> Result<Candidate> {
        let archive = Archive::open(Reader(&rom.data), offset)
            .with_context(|| format!("there is no SDAT archive at offset {offset:#x}"))?;
        let songs = (0..archive.count(Kind::Sequence))
            .filter_map(|i| archive.file(archive.info(Kind::Sequence, i)?, b"SSEQ"))
            .count();
        let effects: usize = (0..archive.count(Kind::SequenceArchive))
            .filter_map(|i| archive.file(archive.info(Kind::SequenceArchive, i)?, b"SSAR"))
            .map(|file| archive::sequence_list(file).iter().flatten().count())
            .sum();
        ensure!(songs + effects > 0, "the SDAT archive at offset {offset:#x} has no songs");
        Ok(Candidate { offset, songs: songs + effects, confidence: 1.0 })
    }

    fn extract(
        &self,
        image: &RomImage,
        candidate: &Candidate,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Project> {
        let archive =
            Archive::open(Reader(&image.data), candidate.offset).context("the archive is damaged")?;
        let total = candidate.songs;
        let mut songs: BTreeMap<SongId, Song> = BTreeMap::new();
        let mut warnings = Vec::new();
        let mut varied = 0;
        let mut add = |song: Found, songs: &mut BTreeMap<SongId, Song>| {
            progress(Progress { done: songs.len(), total });
            let Found { id, name, file, at, start } = song;
            let Some(base) = file.u32(0x18) else { return };
            let data = Reader(file.0.get(base as usize..).unwrap_or_default());
            let read = sequence::parse(data, at);
            varied += usize::from(read.varies);
            for (number, track) in &read.tracks {
                let title = |w: &String| format!("{name}, track {}: {w}", number + 1);
                warnings.extend(track.warnings.iter().map(title));
            }
            songs.insert(id, build_song(id, name, &start, read));
        };
        for index in 0..archive.count(Kind::Sequence) {
            let Some(info) = archive.info(Kind::Sequence, index) else { continue };
            let (Some(file), Some(start)) = (archive.file(info, b"SSEQ"), archive.start(info)) else {
                continue;
            };
            let name = archive.name(Kind::Sequence, index).unwrap_or_else(|| format!("Song {index:03}"));
            add(Found { id: SongId(index), name, file, at: 0, start }, &mut songs);
        }
        parsed::settle_categories(&mut songs);
        for song in songs.values_mut() {
            let player = u32::from(song.origin.as_ref().map_or(0, |o| o.player));
            let player = archive.name(Kind::Player, player).unwrap_or_default();
            if is_effect_name(&song.name) || is_effect_name(&player) {
                song.category = Category::SoundEffect;
            }
        }
        for number in 0..archive.count(Kind::SequenceArchive) {
            let Some(info) = archive.info(Kind::SequenceArchive, number) else { continue };
            let Some(file) = archive.file(info, b"SSAR") else { continue };
            let group = archive
                .name(Kind::SequenceArchive, number)
                .unwrap_or_else(|| format!("Effects {}", number + 1));
            for (index, entry) in archive::sequence_list(file).into_iter().enumerate() {
                let Some((at, start)) = entry else { continue };
                let index = index as u32;
                let id = SongId((number + 1) * ARCHIVE_IDS + index);
                let name =
                    archive.inner_name(number, index).unwrap_or_else(|| format!("{group}, {index:03}"));
                add(Found { id, name, file, at, start }, &mut songs);
                if let Some(song) = songs.get_mut(&id) {
                    song.category = Category::SoundEffect;
                }
            }
        }

        if varied > 0 {
            warnings.push(format!(
                "{varied} songs or effects change with the game or by chance; one version of each was read"
            ));
        }
        progress(Progress { done: total, total });
        Ok(Project {
            name: if image.title.is_empty() { "Untitled".into() } else { image.title.clone() },
            source: Some(image.source_info(candidate.offset)),
            driver: profile(self),
            songs,
            instruments: BTreeMap::new(),
            banks: BTreeMap::new(),
            samples: BTreeMap::new(),
            warnings,
        })
    }
}

struct Found<'a> {
    id: SongId,
    name: String,
    file: Reader<'a>,
    at: u32,
    start: Start,
}

fn build_song(id: SongId, name: String, start: &Start, read: sequence::Parsed) -> Song {
    let (numbers, parsed): (Vec<u8>, Vec<_>) = read.tracks.into_iter().unzip();
    let tempo = parsed::tempo(&parsed, sequence::DEFAULT_BPM);
    let mut tracks = parsed::tracks(parsed, None);
    for (track, number) in tracks.iter_mut().zip(numbers) {
        track.name = format!("Track {}", number + 1);
    }
    let mut song = Song {
        name,
        category: Category::Music,
        favourite: false,
        ticks_per_quarter: sequence::TICKS_PER_QUARTER,
        tempo,
        tracks,
        bank: None,
        reverb: None,
        volume: start.volume,
        priority: start.priority,
        origin: Some(SongOrigin { index: id.0, address: 0, player: start.player.into() }),
    };
    song.category = parsed::guess_category(&song);
    song
}

/// Developers mark sound effects and voices in the names they give them.
fn is_effect_name(name: &str) -> bool {
    name.split('_').any(|word| matches!(word, "SE" | "SFX" | "VOICE") || word.starts_with("PV"))
}

fn profile(driver: &Sdat) -> DriverProfile {
    let spec = |param, min, max, default| ParamSpec { param, min, max, default };
    DriverProfile {
        id: driver.id().into(),
        name: driver.name().into(),
        ticks_per_quarter: sequence::TICKS_PER_QUARTER,
        max_tracks: sequence::MAX_TRACKS.into(),
        max_sample_voices: 16,
        mix_rate: OUTPUT_RATE,
        frame_rate: FRAME_RATE,
        master_volume: 1.0,
        default_reverb: 0,
        params: vec![
            spec(Param::Volume, 0, 127, 127),
            spec(Param::Expression, 0, 127, 127),
            spec(Param::Pan, -64, 63, 0),
            spec(Param::PitchBend, -128, 127, 0),
            spec(Param::BendRange, 0, 127, 2),
            spec(Param::KeyShift, -128, 127, 0),
            spec(Param::ModDepth, 0, 127, 0),
            spec(Param::ModRange, 0, 127, 1),
            spec(Param::LfoSpeed, 0, 127, 16),
            spec(Param::LfoDelay, 0, sequence::LIMIT, 0),
            spec(Param::ModType, 0, 2, 0),
            spec(Param::Portamento, 0, 1, 0),
            spec(Param::PortamentoKey, 0, 127, 60),
            spec(Param::PortamentoTime, 0, 255, 0),
            spec(Param::Sweep, -sequence::LIMIT, sequence::LIMIT, 0),
            spec(Param::Legato, 0, 1, 0),
            spec(Param::Attack, -1, 127, -1),
            spec(Param::Decay, -1, 127, -1),
            spec(Param::Sustain, -1, 127, -1),
            spec(Param::Release, -1, 127, -1),
            spec(Param::Priority, 0, 127, 64),
            spec(Param::MasterVolume, 0, 127, 127),
        ],
    }
}
