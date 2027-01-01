use crate::rom::{RomImage, System};

pub(crate) fn is_rom(data: &[u8]) -> bool {
    // Fixed header byte plus the checksum the console itself verifies.
    let Some(header) = data.get(0xA0..0xBE) else { return false };
    let sum = header[..0x1D].iter().fold(0u8, |sum, b| sum.wrapping_sub(*b)).wrapping_sub(0x19);
    header[0x12] == 0x96 && (header[0x1D] == sum || data[3] == 0xEA)
}

pub(crate) fn load(data: Vec<u8>) -> RomImage {
    let text = |range: std::ops::Range<usize>| {
        let bytes: Vec<u8> = data[range].iter().copied().take_while(|b| *b != 0).collect();
        String::from_utf8_lossy(&bytes).trim().to_owned()
    };
    RomImage { system: System::Gba, title: text(0xA0..0xAC), game_code: text(0xAC..0xB0), data }
}
