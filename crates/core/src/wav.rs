//! Minimal 16-bit PCM WAV reading and writing.

use std::io::{self, Write};

use anyhow::{Context, Result, bail, ensure};

/// Writes interleaved 16-bit PCM. `loop_start` (in frames) adds a loop to the end
/// of the file, which samplers and trackers understand.
pub fn write(
    out: &mut impl Write,
    channels: u16,
    rate: u32,
    root_key: u8,
    loop_start: Option<u32>,
    pcm: &[i16],
) -> io::Result<()> {
    let too_big = || io::Error::new(io::ErrorKind::InvalidInput, "audio too long for a WAV file");
    let data_len = u32::try_from(pcm.len() * 2).map_err(|_| too_big())?;
    let extra = if loop_start.is_some() { 68 } else { 0 };
    let riff_len = data_len.checked_add(36 + extra).ok_or_else(too_big)?;
    let block = channels * 2;

    out.write_all(b"RIFF")?;
    out.write_all(&riff_len.to_le_bytes())?;
    out.write_all(b"WAVEfmt ")?;
    out.write_all(&16u32.to_le_bytes())?;
    out.write_all(&1u16.to_le_bytes())?;
    out.write_all(&channels.to_le_bytes())?;
    out.write_all(&rate.to_le_bytes())?;
    out.write_all(&rate.saturating_mul(u32::from(block)).to_le_bytes())?;
    out.write_all(&block.to_le_bytes())?;
    out.write_all(&16u16.to_le_bytes())?;
    if let Some(start) = loop_start {
        let frames = (pcm.len() / usize::from(channels.max(1))) as u32;
        let period = 1_000_000_000 / rate.max(1);
        out.write_all(b"smpl")?;
        let fields = [
            60,
            0,
            0,
            period,
            u32::from(root_key),
            0,
            0,
            0,
            1,
            0, // header, one loop
            0,
            0,
            start,
            frames.saturating_sub(1),
            0,
            0, // the loop
        ];
        for field in fields {
            out.write_all(&u32::to_le_bytes(field))?;
        }
    }
    out.write_all(b"data")?;
    out.write_all(&data_len.to_le_bytes())?;
    let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
    out.write_all(&bytes)
}

/// Reads the samples of a mono 16-bit PCM WAV.
pub fn read_mono(bytes: &[u8]) -> Result<Vec<i16>> {
    ensure!(bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WAVE", "not a WAV file");
    let mut rest = &bytes[12..];
    let mut format_ok = false;
    while rest.len() >= 8 {
        let (header, body) = rest.split_at(8);
        let len = u32::from_le_bytes(header[4..].try_into()?) as usize;
        let chunk = body.get(..len).context("WAV chunk is cut short")?;
        match &header[..4] {
            b"fmt " => {
                ensure!(len >= 16, "bad WAV format chunk");
                let field = |i: usize| u16::from_le_bytes([chunk[i], chunk[i + 1]]);
                ensure!(field(0) == 1 && field(2) == 1 && field(14) == 16, "expected mono 16-bit PCM");
                format_ok = true;
            }
            b"data" => {
                ensure!(format_ok, "WAV data comes before its format");
                return Ok(chunk.as_chunks().0.iter().map(|b| i16::from_le_bytes(*b)).collect());
            }
            _ => {}
        }
        rest = body.get(len + len % 2..).unwrap_or(&[]);
    }
    bail!("WAV file has no audio data")
}
