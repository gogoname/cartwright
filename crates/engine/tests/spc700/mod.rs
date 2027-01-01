//! The SNES's sound processor, just complete enough to run a game's own driver and
//! see what it tells the sound chip. Instructions take no time here: the timer moves
//! on whenever the driver waits for it.

const CARRY: u8 = 0x01;
const ZERO: u8 = 0x02;
const HALF: u8 = 0x08;
const PAGE: u8 = 0x20;
const OVERFLOW: u8 = 0x40;
const NEGATIVE: u8 = 0x80;

pub struct Spc700 {
    pub ram: Vec<u8>,
    pub dsp: [u8; 128],
    /// Voices started since this was last cleared.
    pub key_on: u8,
    /// What the game has sent.
    pub ports: [u8; 4],
    /// What it sends next, once the driver clears the ports to show it has read them.
    pub reply: [u8; 4],
    a: u8,
    x: u8,
    y: u8,
    sp: u8,
    pc: u16,
    psw: u8,
    waited: bool,
}

impl Spc700 {
    pub fn new(ram: Vec<u8>, entry: u16) -> Self {
        Self {
            ram,
            dsp: [0; 128],
            key_on: 0,
            ports: [0; 4],
            reply: [0; 4],
            a: 0,
            x: 0,
            y: 0,
            sp: 0xEF,
            pc: entry,
            psw: 0,
            waited: false,
        }
    }

    /// Runs until the driver waits for the timer.
    pub fn run_frame(&mut self) {
        self.waited = false;
        for _ in 0..200_000 {
            self.step();
            if self.waited {
                return;
            }
        }
        panic!("the driver is stuck near {:04x}", self.pc);
    }

    fn read(&mut self, at: u16) -> u8 {
        match at {
            0xF3 => self.dsp[usize::from(self.ram[0xF2] & 127)],
            0xF4..=0xF7 => self.ports[usize::from(at - 0xF4)],
            0xFD => {
                self.waited = true;
                1
            }
            // For waiting on the chip, which takes no time here either.
            0xFE => 1,
            0xFF => 0,
            _ => self.ram[usize::from(at)],
        }
    }

    fn write(&mut self, at: u16, value: u8) {
        if at == 0xF3 {
            let register = self.ram[0xF2];
            if register < 128 {
                self.dsp[usize::from(register)] = value;
                if register == 0x4C {
                    self.key_on |= value;
                }
            }
        }
        if at == 0xF1 && value & 0x30 != 0 {
            self.ports = std::mem::take(&mut self.reply);
        }
        // Ports the driver writes are not the ones it reads.
        self.ram[usize::from(at)] = value;
    }

    fn flag(&mut self, flag: u8, on: bool) {
        self.psw = if on { self.psw | flag } else { self.psw & !flag };
    }

    fn has(&self, flag: u8) -> bool {
        self.psw & flag != 0
    }

    fn nz(&mut self, value: u8) -> u8 {
        self.flag(ZERO, value == 0);
        self.flag(NEGATIVE, value & 0x80 != 0);
        value
    }

    fn nz16(&mut self, value: u16) {
        self.flag(ZERO, value == 0);
        self.flag(NEGATIVE, value & 0x8000 != 0);
    }

    fn fetch(&mut self) -> u8 {
        let byte = self.ram[usize::from(self.pc)];
        self.pc = self.pc.wrapping_add(1);
        byte
    }

    fn fetch16(&mut self) -> u16 {
        u16::from_le_bytes([self.fetch(), self.fetch()])
    }

    /// An address in the current direct page.
    fn page(&self, low: u8) -> u16 {
        u16::from(low) | if self.has(PAGE) { 0x100 } else { 0 }
    }

    fn direct(&mut self, index: u8) -> u16 {
        let low = self.fetch().wrapping_add(index);
        self.page(low)
    }

    fn pointer(&mut self, low: u8) -> u16 {
        let (first, second) = (self.page(low), self.page(low.wrapping_add(1)));
        u16::from_le_bytes([self.read(first), self.read(second)])
    }

    fn push(&mut self, value: u8) {
        self.ram[0x100 + usize::from(self.sp)] = value;
        self.sp = self.sp.wrapping_sub(1);
    }

    fn pop(&mut self) -> u8 {
        self.sp = self.sp.wrapping_add(1);
        self.ram[0x100 + usize::from(self.sp)]
    }

    fn call(&mut self, to: u16) {
        let [low, high] = self.pc.to_le_bytes();
        self.push(high);
        self.push(low);
        self.pc = to;
    }

    fn branch(&mut self, taken: bool) {
        let distance = self.fetch() as i8;
        if taken {
            self.pc = self.pc.wrapping_add_signed(distance.into());
        }
    }

    /// The accumulator's ways of addressing memory, by the opcode's low five bits.
    fn operand(&mut self, mode: u8) -> u16 {
        match mode {
            0x04 => self.direct(0),
            0x05 => self.fetch16(),
            0x06 => self.page(self.x),
            0x07 => {
                let low = self.fetch().wrapping_add(self.x);
                self.pointer(low)
            }
            0x14 => self.direct(self.x),
            0x15 => self.fetch16().wrapping_add(self.x.into()),
            0x16 => self.fetch16().wrapping_add(self.y.into()),
            0x17 => {
                let low = self.fetch();
                self.pointer(low).wrapping_add(self.y.into())
            }
            _ => unreachable!(),
        }
    }

    fn arithmetic(&mut self, kind: u8, left: u8, right: u8) -> u8 {
        match kind {
            0 => self.nz(left | right),
            1 => self.nz(left & right),
            2 => self.nz(left ^ right),
            3 => {
                self.flag(CARRY, left >= right);
                self.nz(left.wrapping_sub(right));
                left
            }
            _ => {
                let right = if kind == 5 { !right } else { right };
                let carry = u8::from(self.has(CARRY));
                let sum = u16::from(left) + u16::from(right) + u16::from(carry);
                let result = sum as u8;
                self.flag(CARRY, sum > 0xFF);
                self.flag(HALF, (left & 15) + (right & 15) + carry > 15);
                self.flag(OVERFLOW, !(left ^ right) & (left ^ result) & 0x80 != 0);
                self.nz(result)
            }
        }
    }

    fn shift(&mut self, kind: u8, value: u8) -> u8 {
        let carry = u8::from(self.has(CARRY));
        let (result, out) = match kind {
            0 => (value << 1, value & 0x80),
            1 => (value << 1 | carry, value & 0x80),
            2 => (value >> 1, value & 1),
            _ => (value >> 1 | carry << 7, value & 1),
        };
        self.flag(CARRY, out != 0);
        self.nz(result)
    }

    fn change(&mut self, at: u16, change: impl FnOnce(&mut Self, u8) -> u8) {
        let value = self.read(at);
        let value = change(self, value);
        self.write(at, value);
    }

    fn word(&mut self) -> (u8, u16) {
        let low = self.fetch();
        (low, self.pointer(low))
    }

    fn write_word(&mut self, low: u8, value: u16) {
        let [first, second] = value.to_le_bytes();
        self.write(self.page(low), first);
        self.write(self.page(low.wrapping_add(1)), second);
    }

    fn step(&mut self) {
        let opcode = self.fetch();
        let (column, row) = (opcode & 0x1F, opcode >> 5);
        match opcode {
            0x00 => {}
            0x20 => self.flag(PAGE, false),
            0x40 => self.flag(PAGE, true),
            0x60 => self.flag(CARRY, false),
            0x80 => self.flag(CARRY, true),
            0xED => self.psw ^= CARRY,
            0xE0 => self.flag(OVERFLOW | HALF, false),
            0xA0 | 0xC0 => {}
            // Branches.
            0x2F => self.branch(true),
            0x10 => self.branch(!self.has(NEGATIVE)),
            0x30 => self.branch(self.has(NEGATIVE)),
            0x50 => self.branch(!self.has(OVERFLOW)),
            0x70 => self.branch(self.has(OVERFLOW)),
            0x90 => self.branch(!self.has(CARRY)),
            0xB0 => self.branch(self.has(CARRY)),
            0xD0 => self.branch(!self.has(ZERO)),
            0xF0 => self.branch(self.has(ZERO)),
            0x2E | 0xDE => {
                let at = self.direct(if opcode == 0xDE { self.x } else { 0 });
                let value = self.read(at);
                self.branch(value != self.a);
            }
            0x6E => {
                let at = self.direct(0);
                let value = self.read(at).wrapping_sub(1);
                self.write(at, value);
                self.branch(value != 0);
            }
            0xFE => {
                self.y = self.y.wrapping_sub(1);
                self.branch(self.y != 0);
            }
            0x5F => self.pc = self.fetch16(),
            0x1F => {
                let at = self.fetch16().wrapping_add(self.x.into());
                self.pc = u16::from_le_bytes([self.read(at), self.read(at.wrapping_add(1))]);
            }
            0x3F => {
                let to = self.fetch16();
                self.call(to);
            }
            0x4F => {
                let to = 0xFF00 | u16::from(self.fetch());
                self.call(to);
            }
            0x6F => self.pc = u16::from_le_bytes([self.pop(), self.pop()]),
            // Stack.
            0x2D => self.push(self.a),
            0x4D => self.push(self.x),
            0x6D => self.push(self.y),
            0x0D => self.push(self.psw),
            0xAE => self.a = self.pop(),
            0xCE => self.x = self.pop(),
            0xEE => self.y = self.pop(),
            0x8E => self.psw = self.pop(),
            // Single bits.
            _ if opcode & 0x0F == 2 => {
                let at = self.direct(0);
                let bit = 1 << (opcode >> 5);
                self.change(at, |_, v| if opcode & 0x10 == 0 { v | bit } else { v & !bit });
            }
            _ if opcode & 0x0F == 3 => {
                let at = self.direct(0);
                let set = self.read(at) >> (opcode >> 5) & 1 != 0;
                self.branch(set == (opcode & 0x10 == 0));
            }
            0x0E | 0x4E => {
                let at = self.fetch16();
                let a = self.a;
                self.change(at, |cpu, v| {
                    cpu.nz(a.wrapping_sub(v));
                    if opcode == 0x0E { v | a } else { v & !a }
                });
            }
            0x0A | 0x2A | 0x4A | 0x6A | 0x8A | 0xAA | 0xCA | 0xEA => {
                let place = self.fetch16();
                let (at, bit) = (place & 0x1FFF, place >> 13);
                let on = self.read(at) >> bit & 1 != 0;
                let carry = self.has(CARRY);
                match opcode {
                    0x0A => self.flag(CARRY, carry | on),
                    0x2A => self.flag(CARRY, carry | !on),
                    0x4A => self.flag(CARRY, carry & on),
                    0x6A => self.flag(CARRY, carry & !on),
                    0x8A => self.flag(CARRY, carry ^ on),
                    0xAA => self.flag(CARRY, on),
                    0xCA => self.change(at, |_, v| v & !(1 << bit) | u8::from(carry) << bit),
                    _ => self.change(at, |_, v| v ^ 1 << bit),
                }
            }
            // Pairs of bytes.
            0xBA => {
                let (_, value) = self.word();
                [self.a, self.y] = value.to_le_bytes();
                self.nz16(value);
            }
            0xDA => {
                let low = self.fetch();
                self.write_word(low, u16::from_le_bytes([self.a, self.y]));
            }
            0x3A | 0x1A => {
                let (low, value) = self.word();
                let value = if opcode == 0x3A { value.wrapping_add(1) } else { value.wrapping_sub(1) };
                self.write_word(low, value);
                self.nz16(value);
            }
            0x5A | 0x7A | 0x9A => {
                let (_, value) = self.word();
                let ya = u16::from_le_bytes([self.a, self.y]);
                let (result, carry) = if opcode == 0x7A {
                    ya.overflowing_add(value)
                } else {
                    (ya.wrapping_sub(value), ya >= value)
                };
                self.flag(CARRY, carry);
                self.nz16(result);
                if opcode != 0x5A {
                    let other = if opcode == 0x7A { value } else { !value };
                    self.flag(OVERFLOW, !(ya ^ other) & (ya ^ result) & 0x8000 != 0);
                    [self.a, self.y] = result.to_le_bytes();
                }
            }
            0xCF => {
                [self.a, self.y] = (u16::from(self.y) * u16::from(self.a)).to_le_bytes();
                self.nz(self.y);
            }
            0x9E => {
                let (ya, x) = (i32::from(u16::from_le_bytes([self.a, self.y])), i32::from(self.x));
                self.flag(OVERFLOW, self.y >= self.x);
                self.flag(HALF, self.y & 15 >= self.x & 15);
                let (quotient, rest) = if i32::from(self.y) < x * 2 {
                    (ya / x, ya % x)
                } else {
                    (255 - (ya - x * 512) / (256 - x), x + (ya - x * 512) % (256 - x))
                };
                (self.a, self.y) = (quotient as u8, rest as u8);
                self.nz(self.a);
            }
            0x9F => {
                self.a = self.a.rotate_left(4);
                self.nz(self.a);
            }
            // Copies between registers.
            0x7D => self.a = self.nz(self.x),
            0xDD => self.a = self.nz(self.y),
            0x5D => self.x = self.nz(self.a),
            0xFD => self.y = self.nz(self.a),
            0x9D => self.x = self.nz(self.sp),
            0xBD => self.sp = self.x,
            0xFA => {
                let from = self.direct(0);
                let value = self.read(from);
                let to = self.direct(0);
                self.write(to, value);
            }
            0x8F => {
                let value = self.fetch();
                let to = self.direct(0);
                self.write(to, value);
            }
            0xBF | 0xAF => {
                let at = self.page(self.x);
                if opcode == 0xBF {
                    self.a = self.read(at);
                    self.nz(self.a);
                } else {
                    self.write(at, self.a);
                }
                self.x = self.x.wrapping_add(1);
            }
            // X and Y.
            0xCD => {
                self.x = self.fetch();
                self.nz(self.x);
            }
            0x8D => {
                self.y = self.fetch();
                self.nz(self.y);
            }
            0xF8 | 0xF9 | 0xE9 | 0xEB | 0xFB | 0xEC => {
                let at = match opcode {
                    0xF9 => self.direct(self.y),
                    0xFB => self.direct(self.x),
                    0xE9 | 0xEC => self.fetch16(),
                    _ => self.direct(0),
                };
                let value = self.read(at);
                self.nz(value);
                *(if matches!(opcode, 0xF8 | 0xF9 | 0xE9) { &mut self.x } else { &mut self.y }) = value;
            }
            0xD8 | 0xD9 | 0xC9 | 0xCB | 0xDB | 0xCC => {
                let at = match opcode {
                    0xD9 => self.direct(self.y),
                    0xDB => self.direct(self.x),
                    0xC9 | 0xCC => self.fetch16(),
                    _ => self.direct(0),
                };
                self.write(at, if matches!(opcode, 0xD8 | 0xD9 | 0xC9) { self.x } else { self.y });
            }
            0xC8 | 0x3E | 0x1E | 0xAD | 0x7E | 0x5E => {
                let value = match opcode {
                    0xC8 | 0xAD => self.fetch(),
                    _ => {
                        let at = if opcode & 0x20 != 0 { self.direct(0) } else { self.fetch16() };
                        self.read(at)
                    }
                };
                let left = if matches!(opcode, 0xC8 | 0x3E | 0x1E) { self.x } else { self.y };
                self.arithmetic(3, left, value);
            }
            0xBC | 0x9C => {
                self.a = if opcode == 0xBC { self.a.wrapping_add(1) } else { self.a.wrapping_sub(1) };
                self.nz(self.a);
            }
            0x3D | 0x1D => {
                self.x = if opcode == 0x3D { self.x.wrapping_add(1) } else { self.x.wrapping_sub(1) };
                self.nz(self.x);
            }
            0xFC | 0xDC => {
                self.y = if opcode == 0xFC { self.y.wrapping_add(1) } else { self.y.wrapping_sub(1) };
                self.nz(self.y);
            }
            0xAB | 0xBB | 0xAC | 0x8B | 0x9B | 0x8C => {
                let at = match opcode & 0x1F {
                    0x0B => self.direct(0),
                    0x1B => self.direct(self.x),
                    _ => self.fetch16(),
                };
                let step = if opcode & 0x20 != 0 { 1 } else { u8::MAX };
                self.change(at, |cpu, v| cpu.nz(v.wrapping_add(step)));
            }
            0x1C | 0x3C | 0x5C | 0x7C => self.a = self.shift(row, self.a),
            _ if opcode < 0x80 && matches!(column, 0x0B | 0x1B | 0x0C) => {
                let at = match column {
                    0x0B => self.direct(0),
                    0x1B => self.direct(self.x),
                    _ => self.fetch16(),
                };
                self.change(at, |cpu, v| cpu.shift(row, v));
            }
            // The accumulator and memory.
            0xE8 => {
                self.a = self.fetch();
                self.nz(self.a);
            }
            _ if row < 6 && matches!(column, 0x09 | 0x18) => {
                let value = if column == 0x18 {
                    self.fetch()
                } else {
                    let from = self.direct(0);
                    self.read(from)
                };
                let at = self.direct(0);
                self.change(at, |cpu, v| cpu.arithmetic(row, v, value));
            }
            _ if row < 6 && column == 0x08 => {
                let value = self.fetch();
                self.a = self.arithmetic(row, self.a, value);
            }
            _ if matches!(column, 0x04..=0x07 | 0x14..=0x17) => {
                let at = self.operand(column);
                if row == 6 {
                    self.write(at, self.a);
                } else {
                    let value = self.read(at);
                    self.a = if row == 7 { self.nz(value) } else { self.arithmetic(row, self.a, value) };
                }
            }
            _ => panic!("instruction {opcode:02x} at {:04x} isn't supported", self.pc.wrapping_sub(1)),
        }
    }
}
