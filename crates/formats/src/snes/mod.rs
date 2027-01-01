// The sound drivers will use this.
#[allow(dead_code)]
mod upload;

use crate::rom::{RomImage, System};

/// Where the cartridge's header is, for each way of wiring up its memory.
const HEADERS: [(usize, Mapping); 2] = [(0x7FC0, Mapping::Low), (0xFFC0, Mapping::High)];
const BANK: usize = 0x8000;
/// Added in front of the ROM by some old copying devices.
const COPIER_HEADER: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mapping {
    /// The upper half of each bank holds 32 KB of ROM.
    Low,
    /// Whole banks of 64 KB.
    High,
}

impl Mapping {
    fn of(rom: &[u8]) -> Option<Self> {
        HEADERS.into_iter().find(|(at, _)| has_header(rom, *at)).map(|(_, mapping)| mapping)
    }

    /// Position in the ROM of an address as the console sees it.
    fn offset(self, bank: u8, address: u16) -> Option<usize> {
        let address = usize::from(address);
        match self {
            _ if matches!(bank, 0x7E | 0x7F) => None,
            Self::Low => address.checked_sub(BANK).map(|low| usize::from(bank & 0x7F) * BANK + low),
            Self::High if bank & 0x40 == 0 && address < BANK => None,
            Self::High => Some(usize::from(bank & 0x3F) * 0x10000 + address),
        }
    }
}

/// The console's own checksum and its complement cancel out.
fn has_header(rom: &[u8], at: usize) -> bool {
    let Some(&[a, b, c, d]) = rom.get(at + 0x1C..at + 0x20) else { return false };
    let title = &rom[at..at + 21];
    (a ^ c, b ^ d) == (0xFF, 0xFF) && title.iter().all(|c| *c >= 0x20) && title.iter().any(|c| *c > 0x20)
}

fn without_copier_header(data: &[u8]) -> &[u8] {
    if data.len() % 1024 == COPIER_HEADER { &data[COPIER_HEADER..] } else { data }
}

pub(crate) fn is_rom(data: &[u8]) -> bool {
    Mapping::of(without_copier_header(data)).is_some()
}

pub(crate) fn load(mut data: Vec<u8>) -> RomImage {
    let extra = data.len() - without_copier_header(&data).len();
    data.drain(..extra);
    let at = HEADERS.into_iter().map(|h| h.0).find(|at| has_header(&data, *at)).unwrap_or(HEADERS[0].0);
    let text = |bytes: &[u8]| {
        let plain = |b: &u8| if b.is_ascii_graphic() { char::from(*b) } else { ' ' };
        bytes.iter().map(plain).collect::<String>().trim().to_owned()
    };
    // Only later games have a code.
    let coded = data[at + 0x1A] == 0x33;
    RomImage {
        system: System::Snes,
        title: text(&data[at..at + 21]),
        game_code: if coded { text(&data[at - 0x0E..at - 0x0A]) } else { String::new() },
        data,
    }
}
