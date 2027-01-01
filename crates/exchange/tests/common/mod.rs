use cartwright_core::*;

/// A track's notes as heard: with instruments worked out, silent ones left out, and
/// same-key overlaps cut short as MIDI requires.
pub fn heard(track: &Track) -> Vec<(u32, u32, u8, u8, InstrumentId)> {
    let notes: Vec<(&Note, InstrumentId)> =
        track.notes.iter().filter_map(|note| Some((note, track.instrument_of(note)?))).collect();
    let mut out = Vec::new();
    for (i, (note, instrument)) in notes.iter().enumerate() {
        let next = notes[i + 1..].iter().find(|(n, _)| n.key == note.key).map_or(u32::MAX, |(n, _)| n.start);
        let length = note.length.max(1).min(next - note.start);
        if length > 0 {
            out.push((note.start, length, note.key, note.velocity, *instrument));
        }
    }
    out.sort();
    out
}
