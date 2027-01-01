pub mod sdat;

use crate::rom::{Reader, RomImage, System};

/// Checksum of the logo every cartridge must carry.
const LOGO_CHECKSUM: u16 = 0xCF56;

pub(crate) fn is_rom(data: &[u8]) -> bool {
    data.len() >= 0x200 && Reader(data).u16(0x15C) == Some(LOGO_CHECKSUM)
}

pub(crate) fn load(data: Vec<u8>) -> RomImage {
    let text = |range: std::ops::Range<usize>| {
        let bytes: Vec<u8> = data[range].iter().copied().take_while(|b| *b != 0).collect();
        String::from_utf8_lossy(&bytes).trim().to_owned()
    };
    RomImage { system: System::Nds, title: text(0..12), game_code: text(12..16), data }
}
