//! What a driver reads from a song, and the work of turning it into the shared
//! model that is the same for all of them.

use std::collections::BTreeMap;

use cartwright_core::{
    Category, InstrumentId, LoopRange, Note, Param, Point, ProgramChange, RawEvent, Song, SongId, TempoPoint,
    Track,
};

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ParsedNote {
    pub start: u32,
    pub length: u32,
    pub key: u8,
    pub velocity: u8,
    pub program: Option<u16>,
}

#[derive(Debug, Default)]
pub(crate) struct ParsedTrack {
    pub notes: Vec<ParsedNote>,
    pub programs: Vec<(u32, u16)>,
    pub automation: BTreeMap<Param, Vec<Point>>,
    pub tempo: Vec<TempoPoint>,
    pub raw: Vec<RawEvent>,
    pub loop_range: Option<LoopRange>,
    pub end: u32,
    pub warnings: Vec<String>,
}

/// Any track may set the tempo, and it applies to the whole song.
pub(crate) fn tempo(parsed: &[ParsedTrack], default: f64) -> Vec<TempoPoint> {
    let mut tempo: Vec<TempoPoint> = parsed.iter().flat_map(|t| t.tempo.iter().copied()).collect();
    tempo.sort_by_key(|t| t.tick);
    if tempo.first().is_none_or(|t| t.tick > 0) {
        tempo.insert(0, TempoPoint { tick: 0, bpm: default });
    }
    // Keep the last change on each tick.
    tempo.reverse();
    tempo.dedup_by_key(|t| t.tick);
    tempo.reverse();
    tempo
}

pub(crate) fn tracks(parsed: Vec<ParsedTrack>, programs: Option<&BTreeMap<u16, InstrumentId>>) -> Vec<Track> {
    let lookup = |program: u16| programs.and_then(|p| p.get(&program)).copied();
    let build = |(i, track): (usize, ParsedTrack)| {
        let programs: Vec<ProgramChange> = track
            .programs
            .iter()
            .map(|&(tick, program)| ProgramChange { tick, program, instrument: lookup(program) })
            .collect();
        let note = |note: &ParsedNote| {
            let current = programs[..programs.partition_point(|p| p.tick <= note.start)].last();
            let differs = note.program.is_some() && current.map(|p| p.program) != note.program;
            Note {
                start: note.start,
                length: note.length,
                key: note.key,
                velocity: note.velocity,
                instrument: if differs { note.program.and_then(lookup) } else { None },
            }
        };
        Track {
            name: format!("Track {}", i + 1),
            notes: track.notes.iter().map(note).collect(),
            programs,
            automation: track.automation,
            raw: track.raw,
            loop_range: track.loop_range,
            end: track.end,
        }
    };
    parsed.into_iter().enumerate().map(build).collect()
}

/// The ROM doesn't say which entries are sound effects, so go by size.
pub(crate) fn guess_category(song: &Song) -> Category {
    let voices = song.tracks.iter().filter(|t| !t.is_silent()).count();
    let long = song.duration() >= 12.0 || (song.loops() && song.duration() >= 5.0);
    if voices >= 3 || (voices >= 1 && long) { Category::Music } else { Category::SoundEffect }
}

/// Games dedicate each music player to one purpose, so when nearly all of a
/// player's songs look alike, the odd ones out were probably guessed wrong.
pub(crate) fn settle_categories(songs: &mut BTreeMap<SongId, Song>) {
    let mut players: BTreeMap<u16, (usize, usize)> = BTreeMap::new();
    let audible = |song: &Song| song.note_count() > 0;
    let player = |song: &Song| song.origin.as_ref().map_or(0, |o| o.player);
    for song in songs.values().filter(|s| audible(s)) {
        let (music, total) = players.entry(player(song)).or_default();
        *music += usize::from(song.category == Category::Music);
        *total += 1;
    }
    for song in songs.values_mut().filter(|s| audible(s)) {
        let (music, total) = players[&player(song)];
        // Anything shorter than a second is a placeholder, not a jingle.
        if music * 10 >= total * 9 && song.duration() >= 1.0 {
            song.category = Category::Music;
        } else if music * 10 <= total {
            song.category = Category::SoundEffect;
        }
    }
}
