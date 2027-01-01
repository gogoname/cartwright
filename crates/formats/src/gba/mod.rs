pub mod mp2k;

use crate::rom::{Reader, RomImage, System};

const ROM_BASE: u32 = 0x0800_0000;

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

impl Reader<'_> {
    /// Converts a GBA address to an offset if it points inside the ROM.
    fn gba_offset(self, address: u32) -> Option<u32> {
        let offset = address.checked_sub(ROM_BASE)?;
        ((offset as usize) < self.0.len()).then_some(offset)
    }

    fn gba_pointer(self, at: u32) -> Option<u32> {
        self.gba_offset(self.u32(at)?)
    }
}
