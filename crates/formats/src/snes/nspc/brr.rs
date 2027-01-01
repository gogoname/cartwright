//! The sound chip's compressed samples: blocks of nine bytes that hold 16 values.

use std::sync::Arc;

use crate::snes::upload::Memory;

const BLOCK: u16 = 9;
const BLOCK_SAMPLES: usize = 16;
/// Times round a loop to look for the point where it repeats exactly.
const MAX_ROUNDS: usize = 16;

pub(super) struct Decoded {
    pub pcm: Arc<[i16]>,
    pub loop_start: Option<u32>,
}

/// Values are predicted from the two before, so a loop may differ on its first
/// rounds. Those are written out until it settles.
pub(super) fn decode(memory: &Memory, start: u16, loop_address: u16) -> Option<Decoded> {
    let mut pcm: Vec<i16> = Vec::new();
    let mut before = [0i32; 2];
    let mut at = start;
    // The state each time the loop begins, and how much had been decoded.
    let mut rounds: Vec<([i32; 2], usize)> = Vec::new();
    if loop_address == start {
        rounds.push((before, 0));
    }
    loop {
        let block: [u8; BLOCK as usize] = memory.array(at)?;
        let header = block[0];
        if header & 3 == 1 && !pcm.is_empty() {
            // The chip goes quiet as soon as it meets a last block that doesn't loop.
            break;
        }
        for byte in &block[1..] {
            for nibble in [byte >> 4, byte & 15] {
                pcm.push(step(header, nibble, &mut before));
            }
        }
        at = at.checked_add(BLOCK)?;
        if header & 1 != 0 {
            if header & 2 == 0 {
                break;
            }
            let start = rounds.iter().find(|(state, _)| *state == before).map(|(_, at)| *at);
            if start.is_some() || rounds.len() >= MAX_ROUNDS {
                let loop_start = start.or(rounds.last().map(|r| r.1)).unwrap_or(0) as u32;
                return Some(Decoded { pcm: pcm.into(), loop_start: Some(loop_start) });
            }
            rounds.push((before, pcm.len()));
            at = loop_address;
        } else if at == loop_address && rounds.is_empty() {
            rounds.push((before, pcm.len()));
        }
        if pcm.len() > BLOCK_SAMPLES * 0x10000 / usize::from(BLOCK) * 2 {
            return None;
        }
    }
    Some(Decoded { pcm: pcm.into(), loop_start: None })
}

fn step(header: u8, nibble: u8, before: &mut [i32; 2]) -> i16 {
    let [old, older] = *before;
    let value = i32::from((nibble << 4) as i8 >> 4);
    let shift = header >> 4;
    // Shifts above 12 aren't meant to be used, and leave only the sign.
    let value = if shift <= 12 { (value << shift) >> 1 } else { (value >> 3) << 11 };
    let predicted = match header >> 2 & 3 {
        0 => 0,
        1 => (old >> 1) + (-old >> 5),
        2 => old + ((-old * 3) >> 6) - (older >> 1) + (older >> 5),
        _ => old + ((-old * 13) >> 7) - (older >> 1) + (((older >> 1) * 3) >> 4),
    };
    let value = (value + predicted).clamp(-0x8000, 0x7FFF);
    // Too loud a value wraps round.
    let result = (value * 2) as i16;
    *before = [result.into(), old];
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_build_on_those_before() {
        let mut before = [0x1000, 0x800];
        assert_eq!(step(0xC4, 1, &mut before), (2048 + 2048 - 128) * 2);
        assert_eq!(before, [7936, 0x1000]);
        assert_eq!(step(0xC8, 0xF, &mut before), (-2048 + 7936 - 372 - 2048 + 128) * 2);
        // Without prediction, a shift too large leaves only the sign.
        assert_eq!((step(0xD0, 7, &mut before), step(0xF0, 8, &mut before)), (0, -4096));
    }
}
