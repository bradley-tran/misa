//! Test-only RV32IMA interpreter. Decode, walk guest tables and take traps
//! independently of the JIT and the partition's runtime.
use crate::{
    abi::*,
    elf::Image,
    sv32::{R, W, X},
};

type Fault = (u32, u32); // cause, value

#[derive(Clone)]
struct Reference {
    cpu: Cpu,
    ram: Vec<u32>,
    supervisor: bool,
    instruction: Option<u32>,
}

fn sign(value: u32, bits: u32) -> u32 {
    ((value << (32 - bits)) as i32 >> (32 - bits)) as u32
}

impl Reference {
    fn new(image: &Image) -> Self {
        let mut ram = vec![0; RAM_SIZE / 4];
        image.install(&mut ram);
        let mut cpu = Cpu {
            pc: image.entry,
            ..Cpu::default()
        };
        if !image.supervisor {
            cpu.satp = 1 << 31;
            cpu.x[2] = 0x8000_0000;
        }
        Self {
            cpu,
            ram,
            supervisor: image.supervisor,
            instruction: None,
        }
    }

    // Always consult physical memory. No caches, production mapping types,
    // or shared page-walk code. Only naturally aligned accesses reach here.
    fn physical(&mut self, va: u32, permission: u32) -> Result<usize, Fault> {
        let (bad_address, denied) = match permission {
            X => ((1, va), (12, va)),
            R => ((5, va), (13, va)),
            W => ((7, va), (15, va)),
            _ => unreachable!(),
        };
        let cpu = &self.cpu;
        let bytes = self.ram.len() * 4;
        if cpu.satp >> 31 == 0 {
            return ((va as usize) < bytes)
                .then_some(va as usize)
                .ok_or(bad_address);
        }
        let mut ppn = cpu.satp & 0x3f_ffff;
        for (level, index) in [(1, va >> 22), (0, (va >> 12) & 1023)] {
            let slot = self
                .ram
                .get_mut(ppn as usize * 1024 + index as usize)
                .ok_or(bad_address)?;
            let flags = *slot & 255;
            ppn = *slot >> 10;
            if flags & 1 == 0 || flags & 6 == 4 {
                return Err(denied);
            }
            if flags & 14 == 0 {
                if flags & 0xd0 != 0 {
                    return Err(denied);
                }
                continue;
            }
            let user_page = flags & 16 != 0;
            if cpu.user == 1 && !user_page
                || cpu.user == 0 && user_page && (permission == X || cpu.sstatus & SUM == 0)
            {
                return Err(denied);
            }
            let mxr = permission == R && cpu.sstatus & MXR != 0 && flags & X != 0;
            if flags & permission == 0 && !mxr {
                return Err(denied);
            }
            if level == 1 {
                if ppn & 1023 != 0 {
                    return Err(denied);
                }
                ppn += (va >> 12) & 1023;
            }
            let pa = ppn as usize * PAGE + (va as usize % PAGE);
            if pa >= bytes {
                return Err(bad_address);
            }
            *slot |= if permission == W { 0xc0 } else { 0x40 };
            return Ok(pa);
        }
        Err(denied)
    }

    fn read(&mut self, va: u32, width: usize, fetch: bool) -> Result<u32, Fault> {
        if !(va as usize).is_multiple_of(width) {
            return Err((if fetch { 0 } else { 4 }, va));
        }
        let pa = self.physical(va, if fetch { X } else { R })?;
        let mut bytes = [0; 4];
        bytes[..width].copy_from_slice(&object::pod::bytes_of_slice(&self.ram)[pa..pa + width]);
        Ok(u32::from_le_bytes(bytes))
    }

    fn write(&mut self, va: u32, width: usize, value: u32) -> Result<(), Fault> {
        if !(va as usize).is_multiple_of(width) {
            return Err((6, va));
        }
        let pa = self.physical(va, W)?;
        object::pod::bytes_of_slice_mut(&mut self.ram)[pa..pa + width]
            .copy_from_slice(&value.to_le_bytes()[..width]);
        self.cpu.reservation = 0;
        Ok(())
    }

    fn step(&mut self) -> Option<Outcome> {
        self.instruction = None;
        let c = &mut self.cpu;
        let external = c.external_pending & c.sie & 512 != 0;
        let timer = c.deadline != u64::MAX && c.time >= c.deadline && c.sie & 32 != 0;
        if c.config.has_sbi() && (external || timer) && (c.user == 1 || c.sstatus & 2 != 0) {
            c.stval = 0;
            if external {
                c.scause = 0x8000_0009;
                c.external_interrupts += 1;
            } else {
                c.scause = 0x8000_0005;
                c.timer_interrupts += 1;
            }
            if let Some(stop) = self.take_trap() {
                return Some(stop);
            }
        }
        match self.execute() {
            Ok(result) => result,
            Err((cause, value)) => {
                self.cpu.scause = cause;
                self.cpu.stval = value;
                self.take_trap()
            }
        }
    }

    fn take_trap(&mut self) -> Option<Outcome> {
        let c = &mut self.cpu;
        c.sepc = c.pc;
        c.reservation = 0;
        if c.vector_set == 0 {
            return Some(Outcome::Trap);
        }
        c.sstatus = (c.sstatus & (SUM | MXR)) | ((c.sstatus & SIE) << 4) | ((1 - c.user) << 8);
        c.user = 0;
        c.pc = c.stvec;
        None
    }

    fn atomic(&mut self, w: u32, address: u32, rhs: u32) -> Result<u32, Fault> {
        let op = w >> 27;
        let illegal = (2, w);
        if op == 2 {
            if w & 0x01f0_0000 != 0 {
                return Err(illegal);
            }
            if address & 3 != 0 {
                return Err((4, address));
            }
            let pa = self.physical(address, R)?;
            self.cpu.reservation = pa as u32 + 1;
            return Ok(self.ram[pa / 4]);
        }
        let combine: fn(u32, u32) -> u32 = match op {
            0 => u32::wrapping_add,
            1 | 3 => |_, b| b,
            4 => |a, b| a ^ b,
            8 => |a, b| a | b,
            12 => |a, b| a & b,
            16 => |a, b| if (a as i32) < (b as i32) { a } else { b },
            20 => |a, b| if (a as i32) > (b as i32) { a } else { b },
            24 => u32::min,
            28 => u32::max,
            _ => return Err(illegal),
        };
        if address & 3 != 0 {
            return Err((6, address));
        }
        let pa = self.physical(address, W)?;
        let reservation = self.cpu.reservation;
        self.cpu.reservation = 0;
        if op == 3 && reservation != pa as u32 + 1 {
            return Ok(1);
        }
        let old = self.ram[pa / 4];
        self.ram[pa / 4] = combine(old, rhs);
        Ok(if op == 3 { 0 } else { old })
    }

    fn csr(&mut self, w: u32, a: u32) -> Result<u32, Fault> {
        let c = &mut self.cpu;
        let register = w >> 20;
        let old = match register {
            0x104 if c.config.has_sbi() => c.sie,
            0x106 if c.config.has_sbi() => c.scounteren,
            0x144 if c.config.has_sbi() => {
                c.external_pending | u32::from(c.deadline != u64::MAX && c.deadline <= c.time) << 5
            }
            0xc01 if c.config.has_sbi() => c.time as u32,
            0xc81 if c.config.has_sbi() => (c.time >> 32) as u32,
            0x100 => c.sstatus,
            0x105 => c.stvec,
            0x140 => c.sscratch,
            0x141 => c.sepc,
            0x142 => c.scause,
            0x143 => c.stval,
            0x180 => c.satp,
            _ => return Err((2, w)),
        };
        let rs = (w >> 15) & 31;
        let value = match w >> 12 & 7 {
            1 => a,
            5 => rs,
            2 | 3 | 6 | 7 if rs == 0 => return Ok(old),
            2 => old | a,
            3 => old & !a,
            6 => old | rs,
            7 => old & !rs,
            _ => return Err((2, w)),
        };
        match register {
            0x104 => c.sie = value & 544,
            0x106 => c.scounteren = value & 2,
            0x144 => (),
            0xc01 | 0xc81 => return Err((2, w)),
            0x100 => c.sstatus = value & 0x000c_0122,
            0x105 => {
                c.stvec = value & !3;
                c.vector_set = 1;
            }
            0x140 => c.sscratch = value,
            0x141 => c.sepc = value & !3,
            0x142 => c.scause = value,
            0x143 => c.stval = value,
            0x180 => {
                c.satp = if value >> 31 == 0 {
                    0
                } else {
                    value & 0x803f_ffff
                };
                c.reservation = 0;
            }
            _ => unreachable!(),
        }
        Ok(old)
    }

    fn execute(&mut self) -> Result<Option<Outcome>, Fault> {
        let w = self.read(self.cpu.pc, 4, true)?;
        // SBI lockstep uses single-instruction blocks.
        if self.cpu.config.has_sbi() {
            self.cpu.time = self.cpu.time.wrapping_add(1);
        }
        self.instruction = Some(w);
        let op = w & 127;
        let rd = (w >> 7 & 31) as usize;
        let a = self.cpu.x[(w >> 15 & 31) as usize];
        let b = self.cpu.x[(w >> 20 & 31) as usize];
        let f = w >> 12 & 7;
        let hi = w >> 25;
        let imm = sign(w >> 20, 12);
        let link = self.cpu.pc.wrapping_add(4);
        let mut next = link;
        let illegal = (2, w);
        let value = match op {
            0x37 => Some(w & !4095),
            0x17 => Some(self.cpu.pc.wrapping_add(w & !4095)),
            0x6f => {
                let offset =
                    (w >> 31 << 20) | (w & 0xff000) | (w >> 20 & 1) << 11 | (w >> 21 & 1023) << 1;
                next = self.cpu.pc.wrapping_add(sign(offset, 21));
                Some(link)
            }
            0x67 if f == 0 => {
                next = a.wrapping_add(imm) & !1;
                Some(link)
            }
            0x63 => {
                let taken = match f {
                    0 => a == b,
                    1 => a != b,
                    4 => (a as i32) < b as i32,
                    5 => (a as i32) >= b as i32,
                    6 => a < b,
                    7 => a >= b,
                    _ => return Err(illegal),
                };
                if taken {
                    let offset = (w >> 31 << 12)
                        | (w >> 7 & 1) << 11
                        | (w >> 25 & 63) << 5
                        | (w >> 8 & 15) << 1;
                    next = self.cpu.pc.wrapping_add(sign(offset, 13));
                }
                None
            }
            3 if matches!(f, 0..=2 | 4 | 5) => {
                let width = 1 << (f & 3);
                let raw = self.read(a.wrapping_add(imm), width, false)?;
                Some(if f < 4 {
                    sign(raw, width as u32 * 8)
                } else {
                    raw
                })
            }
            0x23 if f <= 2 => {
                let displacement = sign(hi << 5 | rd as u32, 12);
                self.write(a.wrapping_add(displacement), 1 << f, b)?;
                None
            }
            0x2f if f == 2 => Some(self.atomic(w, a, b)?),
            0x33 if hi == 1 => {
                let sa = a as i32;
                let sb = b as i32;
                Some(match f {
                    0 => a.wrapping_mul(b),
                    1 => ((sa as i64 * sb as i64) >> 32) as u32,
                    2 => ((sa as i64 * b as i64) >> 32) as u32,
                    3 => ((a as u64 * b as u64) >> 32) as u32,
                    4 if b != 0 => sa.wrapping_div(sb) as u32,
                    5 if b != 0 => a / b,
                    6 if b != 0 => sa.wrapping_rem(sb) as u32,
                    7 if b != 0 => a % b,
                    4 | 5 => u32::MAX,
                    _ => a,
                })
            }
            0x13 | 0x33 => {
                let rhs = if op == 0x13 { imm } else { b };
                let variant = if op == 0x13 && f != 1 && f != 5 {
                    0
                } else {
                    hi
                };
                Some(match (f, variant) {
                    (0, 0) => a.wrapping_add(rhs),
                    (0, 32) => a.wrapping_sub(rhs),
                    (1, 0) => a.wrapping_shl(rhs),
                    (2, 0) => ((a as i32) < rhs as i32) as u32,
                    (3, 0) => (a < rhs) as u32,
                    (4, 0) => a ^ rhs,
                    (5, 0) => a.wrapping_shr(rhs),
                    (5, 32) => (a as i32).wrapping_shr(rhs) as u32,
                    (6, 0) => a | rhs,
                    (7, 0) => a & rhs,
                    _ => return Err(illegal),
                })
            }
            0x0f if f <= 1 => None,
            _ if w == 0x73 && self.cpu.user == 1 => return Err((8, 0)),
            _ if w == 0x73 && self.cpu.config.has_sbi() => {
                // Model TIME independently for the lockstep tests. Hand other
                // supervisor calls to the test guest's own host-side checks.
                if self.cpu.x[16..18] == [0, 0x5449_4d45] {
                    self.cpu.deadline = u64::from(self.cpu.x[10]) | u64::from(self.cpu.x[11]) << 32;
                    self.cpu.x[10..12].fill(0);
                } else {
                    self.cpu.host_event = SBI.into();
                }
                self.cpu.reservation = 0;
                None
            }
            _ if w == 0x73 && self.cpu.x[17] == RESULT_CALL => {
                return Ok(Some(Outcome::Result(self.cpu.x[10])));
            }
            _ if w == 0x73 => return Err((9, 0)),
            _ if w == 0x0010_0073 => return Err((3, self.cpu.pc)),
            0x73 if self.cpu.config.has_sbi()
                && self.cpu.user == 1
                && self.cpu.scounteren & 2 != 0
                && matches!(w >> 20, 0xc01 | 0xc81) =>
            {
                Some(self.csr(w, a)?)
            }
            0x73 if self.supervisor && self.cpu.user == 0 => {
                if w == 0x1020_0073 {
                    let c = &mut self.cpu;
                    next = c.sepc;
                    c.user = 1 - ((c.sstatus >> 8) & 1);
                    c.sstatus = (c.sstatus & (SUM | MXR)) | SPIE | ((c.sstatus & SPIE) >> 4);
                    c.reservation = 0;
                    None
                } else if w == 0x1050_0073 && self.cpu.config.has_sbi() {
                    let c = &mut self.cpu;
                    if c.sie & c.external_pending == 0 && c.sie & 32 != 0 && c.deadline < u64::MAX {
                        let wait = c.deadline.saturating_sub(c.time);
                        c.time += wait;
                        c.idle_ticks = c.idle_ticks.wrapping_add(wait);
                    }
                    None
                } else if hi == 9 && f == 0 && rd == 0 {
                    None
                } else {
                    Some(self.csr(w, a)?)
                }
            }
            _ => return Err(illegal),
        };
        if next & 3 != 0 {
            return Err((0, next));
        }
        if let Some(value) = value
            && rd != 0
        {
            self.cpu.x[rd] = value;
        }
        self.cpu.pc = next;
        Ok(None)
    }
}

const CHECKSUM: &[u8] = include_bytes!("../tests/fixtures/checksum.elf");
const SUPERVISOR: &[u8] = include_bytes!("../tests/fixtures/supervisor.elf");

#[test]
fn supervisor_round_trip() {
    let mut reference = Reference::new(&Image::load_supervisor(SUPERVISOR).unwrap());
    let mut traps = vec![];
    for _ in 0..1000 {
        let pc = reference.cpu.pc;
        let user = reference.cpu.user;
        let outcome = reference.step();
        let cpu = &reference.cpu;
        if user == 1 && cpu.user == 0 {
            traps.push((pc, cpu.scause, cpu.stval, cpu.x[10]));
        }
        if let Some(outcome) = outcome {
            assert_eq!(outcome, Outcome::Result(43));
            assert_eq!(cpu.x[18], 42);
            assert_eq!(
                traps,
                [
                    (0x4000_000c, 8, 0, 11),
                    (0x4000_0004, 13, 0x4000_1000, 11),
                    (0x4000_002c, 8, 0, 43),
                ]
            );
            return;
        }
    }
    panic!("supervisor fixture timed out");
}

#[cfg(all(windows, target_arch = "x86_64", target_env = "msvc"))]
mod whp;

#[test]
fn compiled_checksum() {
    let mut reference = Reference::new(&Image::load(CHECKSUM).unwrap());
    let mut called = false;
    let mut returned = false;
    for _ in 0..10_000 {
        called |= reference.cpu.pc == 0x11000;
        returned |= called && reference.cpu.pc >> 12 == 0x10;
        if let Some(outcome) = reference.step() {
            assert_eq!(outcome, Outcome::Result(0x6b5a_d6ad));
            assert!(called && returned);
            assert_eq!(reference.read(0x12100, 4, false).unwrap(), 0x6b5a_d6ad);
            return;
        }
    }
    panic!("checksum timed out");
}

#[test]
fn sbi_supervisor_round_trip() {
    let image =
        crate::rv32::Boot::supervisor(include_bytes!("../tests/fixtures/rv32-sbi.elf")).unwrap();
    let mut reference = Reference {
        cpu: image.cpu,
        ram: vec![0; image.cpu.ram_bytes() / 4],
        supervisor: true,
        instruction: None,
    };
    image.install(object::pod::bytes_of_slice_mut(&mut reference.ram));
    let mut output = Vec::new();
    for _ in 0..1000 {
        assert_eq!(reference.step(), None);
        let c = &mut reference.cpu;
        if std::mem::take(&mut c.host_event) == 0 {
            continue;
        }
        assert_eq!(c.x[16], 0);
        match c.x[17] {
            0x4442_434e => {
                let start = c.x[11] as usize;
                let count = c.x[10] as usize;
                let bytes = object::pod::bytes_of_slice(&reference.ram);
                output.extend_from_slice(&bytes[start..start + count]);
                c.x[10..12].copy_from_slice(&[0, count as u32]);
            }
            0x5352_5354 => {
                assert_eq!(&c.x[10..12], &[1, 0]);
                assert_eq!(output, b"Sv32 active\nTimer handled\n");
                assert_eq!((c.timer_interrupts, c.deadline), (1, u64::MAX));
                assert!(c.idle_ticks > 0);
                return;
            }
            eid => panic!("unexpected SBI extension {eid:#x}"),
        }
    }
    panic!("SBI supervisor timed out");
}
