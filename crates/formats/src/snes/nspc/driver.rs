//! Recognises the driver by its machine code, and reads from that where it keeps
//! everything. Games move it around, but rarely change the code itself.

use crate::snes::upload::Memory;

/// Bytes to look for, where `None` matches anything.
type Pattern = [Option<u8>];

macro_rules! pattern {
    (@ _) => { None };
    (@ $byte:tt) => { Some($byte) };
    ($($byte:tt)*) => { &[$(pattern!(@ $byte)),*] };
}

fn find(memory: &Memory, pattern: &Pattern) -> Option<u16> {
    let matches = |bytes: &[u8]| pattern.iter().zip(bytes).all(|(p, b)| p.is_none_or(|p| p == *b));
    memory.data.windows(pattern.len()).position(matches).map(|at| at as u16)
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Driver {
    pub early: bool,
    /// Where the entry for song 0 would be; songs count from 1.
    pub songs: u16,
    pub instruments: u16,
    /// Early drivers keep drums apart.
    pub drums: Option<u16>,
    pub gates: u16,
    pub velocities: u16,
    pub pan: u16,
    pub filters: u16,
    /// High byte of the sample list's address.
    pub samples: u8,
    pub main_volume: u8,
    /// Fades of volume and pan stop a little before their target, or after.
    pub loose_fades: bool,
}

impl Driver {
    pub fn find(memory: &Memory) -> Option<Self> {
        let at = |pattern: &Pattern, operand: u16| Some(find(memory, pattern)? + operand);
        let byte = |at: u16| memory.u8(at);
        let word = |at: u16| memory.u16(at);
        // Steps of an eighth and velocities: XCN A; AND A,#7; MOV Y,A; MOV A,!gates+Y...
        let gates = at(pattern!(0x9F 0x28 0x07 0xFD 0xF6 _ _ 0xD5 _ _ 0xAE 0x28 0x0F 0xFD 0xF6 _ _), 5)?;
        let filters = word(at(pattern!(0x8D 0x08 0xCF 0x5D 0x8D 0x0F 0xF5 _ _), 7)?);
        let pan = word(at(pattern!(0xEB _ 0xF6 _ _ 0x80 0xB6 _ _ 0xEB _ 0xCF), 7)?);
        // ASL A; MOV X,A; MOV A,!songs-1+X; MOV Y,A; MOV A,!songs-2+X; MOVW $40,YA
        let standard = at(pattern!(0x1C 0x5D 0xF5 _ _ 0xFD 0xF5 _ _ 0xDA _), 7);
        // MOV $0C,#2; ASL A; MOV Y,A; MOV A,!songs-2+Y; MOV $40,A; MOV A,!songs-1+Y; MOV $41,A
        let early = at(pattern!(0x8F 0x02 _ 0x1C 0xFD 0xF6 _ _ 0xC4 _ 0xF6 _ _ 0xC4 _), 6);
        let shared = Self {
            early: false,
            songs: 0,
            instruments: 0,
            drums: None,
            gates: word(gates),
            velocities: word(gates + 10),
            pan,
            filters,
            samples: 0,
            main_volume: 0,
            // An extra OR $5E,$47 before the sum overwrites the flag that says a fade
            // is on its last step.
            loose_fades: find(memory, pattern!(0x09 _ _ 0xDA 0x14 0xDA 0x16)).is_some(),
        };
        if let Some(songs) = standard {
            // MUL YA; MOVW $14,YA; CLRC; ADC $14,#low; ADC $15,#high
            let instruments = at(pattern!(0xCF 0xDA _ 0x60 0x98 _ _ 0x98 _ _), 5)?;
            // Writes to the chip: MOV A,#value; MOV Y,#register; CALL
            let samples = at(pattern!(0xE8 _ 0x8D 0x5D 0x3F), 1)?;
            let main_volume = at(pattern!(0xE8 _ 0x8D 0x0C 0x3F), 1);
            Some(Self {
                songs: word(songs),
                instruments: u16::from_le_bytes([byte(instruments), byte(instruments + 3)]),
                samples: byte(samples),
                main_volume: main_volume.map_or(0x60, byte) & 0x7F,
                ..shared
            })
        } else {
            let table = |pattern: &Pattern| {
                let at = at(pattern, 3)?;
                Some(u16::from_le_bytes([byte(at), byte(at + 3)]))
            };
            // The chip's starting values are in two lists: MOV A,!register+X; MOV Y,A;
            // MOV A,!value+X
            let lists = at(pattern!(0xCD _ 0xF5 _ _ 0xFD 0xF5 _ _ 0x3F), 1)?;
            let (last, registers, values) = (byte(lists), word(lists + 2), word(lists + 6));
            let start = |register: u8| {
                let index = (0..=last).find(|i| byte(registers.wrapping_add((*i).into())) == register)?;
                Some(byte(values.wrapping_add(index.into())))
            };
            Some(Self {
                early: true,
                songs: word(early?),
                instruments: table(pattern!(0x8D 0x05 0x8F _ _ 0x8F _ _ 0xCF))?,
                drums: table(pattern!(0x8D 0x06 0x8F _ _ 0x8F _ _ 0x3F)),
                samples: start(0x5D)?,
                main_volume: start(0x0C)? & 0x7F,
                ..shared
            })
        }
    }
}
