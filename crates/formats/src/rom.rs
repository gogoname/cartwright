use std::fmt;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use cartwright_core::SourceInfo;

use crate::{gba, nds, sha1, snes};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum System {
    Gba,
    Nds,
    Snes,
}

impl fmt::Display for System {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            System::Gba => "Game Boy Advance",
            System::Nds => "Nintendo DS",
            System::Snes => "Super Nintendo",
        })
    }
}

pub struct RomImage {
    pub system: System,
    pub title: String,
    pub game_code: String,
    pub data: Vec<u8>,
}

/// No supported cartridge is larger than this (the biggest DS cards are 512 MB).
const MAX_SIZE: u64 = 512 << 20;

impl RomImage {
    pub fn open(path: &Path) -> Result<Self> {
        let load = || {
            if fs::metadata(path)?.len() > MAX_SIZE {
                bail!("the file is too large to be a supported ROM");
            }
            Self::from_bytes(fs::read(path)?)
        };
        load().with_context(|| format!("could not open {}", path.display()))
    }

    pub fn from_bytes(data: Vec<u8>) -> Result<Self> {
        if data.starts_with(b"PK\x03\x04") || data.starts_with(b"7z\xBC\xAF") {
            bail!("this is a compressed archive; extract the ROM from it first");
        }
        if nds::is_rom(&data) {
            return Ok(nds::load(data));
        }
        if gba::is_rom(&data) {
            return Ok(gba::load(data));
        }
        if snes::is_rom(&data) {
            return Ok(snes::load(data));
        }
        bail!("not a recognised ROM (supported: Game Boy Advance, Nintendo DS, Super Nintendo)")
    }

    pub fn source_info(&self, song_table: u32) -> SourceInfo {
        SourceInfo {
            system: self.system.to_string(),
            title: self.title.clone(),
            game_code: self.game_code.clone(),
            size: self.data.len() as u64,
            sha1: sha1::hex_digest(&self.data),
            song_table,
        }
    }
}

/// Bounds-checked little-endian reads. ROM contents are never trusted.
#[derive(Clone, Copy)]
pub struct Reader<'a>(pub &'a [u8]);

impl<'a> Reader<'a> {
    pub fn bytes(self, at: u32, len: usize) -> Option<&'a [u8]> {
        let at = at as usize;
        self.0.get(at..at.checked_add(len)?)
    }

    pub fn array<const N: usize>(self, at: u32) -> Option<[u8; N]> {
        self.bytes(at, N)?.try_into().ok()
    }

    pub fn u8(self, at: u32) -> Option<u8> {
        self.0.get(at as usize).copied()
    }

    pub fn u16(self, at: u32) -> Option<u16> {
        self.array(at).map(u16::from_le_bytes)
    }

    pub fn u32(self, at: u32) -> Option<u32> {
        self.array(at).map(u32::from_le_bytes)
    }
}
