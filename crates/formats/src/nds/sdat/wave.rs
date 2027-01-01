//! Samples: 8 or 16 bits, or compressed to 4.

use std::sync::Arc;

use cartwright_core::Sample;

use crate::rom::Reader;

/// Rate of the timer that paces the console's sound channels.
pub(super) const TIMER_RATE: f64 = 33_513_982.0 / 2.0;

const STEPS: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88,
    97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449, 494, 544, 598, 658,
    724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272, 2499, 2749, 3024, 3327, 3660,
    4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493, 10442, 11487, 12635, 13899, 15289, 16818,
    18500, 20350, 22385, 24623, 27086, 29794, 32767,
];
const STEP_CHANGE: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];

/// The stored bytes of one sample in a wave archive, header included.
pub(super) fn bytes(archive: Reader<'_>, index: u32) -> Option<&[u8]> {
    if index >= archive.u32(0x38)? {
        return None;
    }
    let at = archive.u32(0x3C + index * 4)?;
    let words = u32::from(archive.u16(at.checked_add(6)?)?).checked_add(archive.u32(at.checked_add(8)?)?)?;
    let size = usize::try_from(words).ok()?.checked_mul(4)?.checked_add(12)?;
    archive.bytes(at, size)
}

pub(super) fn decode(bytes: &[u8]) -> Option<Sample> {
    let header = Reader(bytes);
    let [kind, looped] = header.array(0)?;
    let (rate, timer, start) = (header.u16(2)?, header.u16(4)?, header.u16(6)?);
    let data = bytes.get(12..)?;
    // Loop points count four-byte words.
    let (pcm, start): (Arc<[i16]>, u32) = match kind {
        0 => (data.iter().map(|b| i16::from(*b as i8) << 8).collect(), u32::from(start) * 4),
        1 => (data.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect(), u32::from(start) * 2),
        2 => (decompress(data)?.into(), u32::from(start.saturating_sub(1)) * 8),
        _ => return None,
    };
    let rate = if timer > 0 { TIMER_RATE / f64::from(timer) } else { rate.into() };
    if pcm.is_empty() || !(100.0..=2_000_000.0).contains(&rate) {
        return None;
    }
    Some(Sample {
        name: String::new(),
        rate,
        root_key: 60,
        loop_start: (looped != 0 && (start as usize) < pcm.len()).then_some(start),
        address: None,
        pcm,
    })
}

/// IMA ADPCM: a starting state, then four bits a sample, low half first.
fn decompress(data: &[u8]) -> Option<Vec<i16>> {
    let (header, data) = data.split_first_chunk::<4>()?;
    let mut level = i32::from(i16::from_le_bytes([header[0], header[1]]));
    let mut index = usize::from(header[2] & 0x7F).min(88);
    let mut pcm = Vec::with_capacity(data.len() * 2);
    for code in data.iter().flat_map(|b| [b & 15, b >> 4]) {
        let step = STEPS[index];
        let mut change = step >> 3;
        for (bit, shift) in [(1, 2), (2, 1), (4, 0)] {
            if code & bit != 0 {
                change += step >> shift;
            }
        }
        level = (if code & 8 != 0 { level - change } else { level + change }).clamp(-0x7FFF, 0x7FFF);
        index = (index as i32 + STEP_CHANGE[usize::from(code & 7)]).clamp(0, 88) as usize;
        pcm.push(level as i16);
    }
    Some(pcm)
}
