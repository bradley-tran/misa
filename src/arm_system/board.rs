//! Minimal Versatile/PB. Device time advances on successful block dispatches.
//! All fields live in the partition's state page, separate from guest RAM.
pub const RAM_BYTES: u32 = 128 << 20;
pub const SYS: u32 = 0x1000_0000;
pub const VIC: u32 = 0x1014_0000;
pub const SCTL: u32 = 0x101e_0000;
pub const TIMER: u32 = 0x101e_2000;
pub const UART: u32 = 0x101f_1000;
pub const TIMER_LINE: u32 = 1 << 4;
pub const TIMEBASE: u32 = 1_000_000;
// Leave room for writes in the rest of the current translated block.
pub const BUFFER_LIMIT: u32 = 768;
const ENABLE: u32 = 128;
const PERIODIC: u32 = 64;
const INT_ENABLE: u32 = 32;
const ONE_SHOT: u32 = 1;

#[repr(C)]
#[derive(Default)]
struct Counter {
    load: u32,
    control: u32,
    // Absolute time in ticks of the selected input clock.
    expiry: u64,
    frozen: u32,
    pending: u32,
}

impl Counter {
    fn period(&self) -> u64 {
        if self.control & PERIODIC == 0 {
            1 << 32
        } else {
            u64::from(self.load).max(1)
        }
    }

    fn update(&mut self, now: u64) {
        if self.control & ENABLE == 0 || now < self.expiry {
            return;
        }
        self.pending = 1;
        if self.control & ONE_SHOT != 0 {
            self.control &= !ENABLE;
            self.frozen = 0;
        } else {
            let period = self.period();
            self.expiry = now + period - (now - self.expiry) % period;
        }
    }

    fn value(&self, now: u64) -> u32 {
        if self.control & ENABLE == 0 {
            self.frozen
        } else {
            (self.expiry - now) as u32
        }
    }

    fn access(&mut self, now: u64, reg: u32, write: Option<u32>) -> Option<u32> {
        match (reg, write) {
            (0 | 24, None) => return Some(self.load),
            (0, Some(v)) => {
                self.load = v;
                self.frozen = v;
                self.expiry = now + u64::from(v).max(1);
            }
            (4, None) => return Some(self.value(now)),
            (4, Some(_)) => {} // read-only, written during clocksource setup
            (8, None) => return Some(self.control),
            (8, Some(v)) => {
                // Linux uses a 32-bit counter with no prescaler.
                if v & ENABLE != 0 && v & 14 != 2 {
                    return None;
                }
                self.frozen = self.value(now);
                if self.control & ENABLE == 0 && v & ENABLE != 0 {
                    self.expiry = now + u64::from(self.frozen).max(1);
                }
                self.control = v;
            }
            (12, Some(_)) => self.pending = 0,
            (16, None) => return Some(self.pending),
            (20, None) => return Some(self.pending & (self.control >> 5)),
            (24, Some(v)) => self.load = v,
            _ => return None,
        }
        Some(0)
    }
}

#[repr(C)]
pub struct Board {
    pub ram_bytes: u32,
    pub ticks: u64,
    pub deadline: u64,
    pub irq_tick: u64,
    pub interrupts: u32,
    pub acks: u32,
    pub interrupted_pc: u32,
    pub ack_pc: u32,
    pub fetch_va: u32,
    pub fetch_pa: u32,
    pub mmio: u64,
    pub last_pa: u32,
    pub exceptions: u32,
    pub fault_pc: u32,
    pub fault_kind: u32,
    pub fault_word: u32,
    pub data: u32,
    pub used: u32,
    pub serial: [u8; 1024],
    select: u32,
    enable: u32,
    soft: u32,
    sctl: u32,
    timers: [Counter; 2],
    delivered: u32,
}

impl Board {
    pub fn fault(&mut self, pc: u32, kind: u32, word: u32) {
        if self.exceptions == 0 {
            self.fault_pc = pc;
            self.fault_kind = kind;
            self.fault_word = word;
        }
        self.exceptions += 1;
    }

    pub fn start(&mut self) {
        self.ram_bytes = RAM_BYTES;
        self.deadline = u64::MAX;
    }

    fn lines(&self) -> u32 {
        let timer = self
            .timers
            .iter()
            .any(|t| t.pending != 0 && t.control & INT_ENABLE != 0);
        if timer {
            self.soft | TIMER_LINE
        } else {
            self.soft
        }
    }

    // Versatile selects the 32 kHz reference or the 1 MHz timer clock
    // separately for each input. Round deadlines up to a dispatch tick.
    fn clock(sctl: u32, index: usize) -> u64 {
        if sctl & (1 << (15 + 2 * index)) != 0 {
            TIMEBASE.into()
        } else {
            32_768
        }
    }

    fn counter_time(&self, index: usize) -> u64 {
        self.ticks * Self::clock(self.sctl, index) / u64::from(TIMEBASE)
    }

    fn schedule(&mut self) {
        self.deadline = u64::MAX;
        let mask = self.enable & !self.select;
        if self.lines() & mask != 0 {
            self.deadline = 0;
        } else if mask & TIMER_LINE != 0 {
            for (i, t) in self.timers.iter().enumerate() {
                if t.control & (ENABLE | INT_ENABLE) == ENABLE | INT_ENABLE {
                    let due = (t.expiry * u64::from(TIMEBASE)).div_ceil(Self::clock(self.sctl, i));
                    self.deadline = self.deadline.min(due);
                }
            }
        }
    }

    fn advance(&mut self) {
        for i in 0..self.timers.len() {
            let now = self.counter_time(i);
            self.timers[i].update(now);
        }
    }

    pub fn irq(&mut self, pc: u32) {
        self.advance();
        self.interrupted_pc = pc;
        self.irq_tick = self.ticks;
        self.interrupts += 1;
        self.delivered = u32::from(
            self.timers[0].pending != 0
                && self.timers[0].control & INT_ENABLE != 0
                && self.enable & !self.select & TIMER_LINE != 0,
        );
        self.schedule();
    }

    fn vic(&mut self, offset: u32, write: Option<u32>) -> Option<u32> {
        match (offset, write) {
            (0, None) => return Some(self.lines() & self.enable & !self.select),
            (4, None) => return Some(self.lines() & self.enable & self.select),
            (8, None) => return Some(self.lines()),
            (12, None) => return Some(self.select),
            (12, Some(v)) => self.select = v,
            (16, None) => return Some(self.enable),
            (16, Some(v)) => self.enable |= v,
            (20, Some(v)) => self.enable &= !v,
            (24, None) => return Some(self.soft),
            (24, Some(v)) => self.soft |= v,
            (28, Some(v)) => self.soft &= !v,
            // Linux dispatches using IRQStatus, with vector slots disabled.
            (0x30 | 0x34 | 0x200..=0x23c | 0x300, _) => {}
            _ => return None,
        }
        Some(0)
    }

    pub fn access(&mut self, pc: u32, pa: u32, width: u32, write: Option<u32>) -> Option<u32> {
        self.last_pa = pa;
        let base = pa & !4095;
        let offset = pa & 4095;
        if pa & 3 != 0 || !(width == 4 || base == UART && matches!(width, 1 | 2)) {
            return None;
        }
        self.advance();
        let value = match (base, offset, write) {
            (SYS, 0, None) => 0x4100_7004,
            (SCTL, 0, None) => self.sctl,
            (SCTL, 0, Some(v)) => {
                // Changing a clock preserves the remaining counter value.
                for i in 0..self.timers.len() {
                    if self.timers[i].control & ENABLE != 0 {
                        let left = self.timers[i].expiry - self.counter_time(i);
                        self.timers[i].expiry =
                            self.ticks * Self::clock(v, i) / u64::from(TIMEBASE) + left;
                    }
                }
                self.sctl = v;
                0
            }
            (UART, 0, Some(v)) => {
                *self.serial.get_mut(self.used as usize)? = v as u8;
                self.used += 1;
                0
            }
            (UART, 0x18, None) => 0x90, // TX empty, RX empty, never busy
            (_, 0xfe0..=0xffc, None) => {
                let id: u32 = match base {
                    VIC => 0x0004_1190,
                    TIMER => 0x0014_1804,
                    UART => 0x0014_1011,
                    SCTL => 0x0004_1000,
                    _ => return None,
                };
                let id = if offset < 0xff0 { id } else { 0xb105_f00d };
                id >> (8 * ((offset / 4) & 3)) & 255
            }
            (VIC, _, _) => self.vic(offset, write)?,
            (TIMER, 0..=0x3c, _) => {
                // Linux changes from IRQ to SVC before clearing the source.
                // Masking the VIC during handling must not discard this event.
                if offset == 12
                    && write.is_some()
                    && self.delivered != 0
                    && self.timers[0].pending != 0
                {
                    self.acks += 1;
                    self.ack_pc = pc;
                    self.delivered = 0;
                }
                let i = (offset / 32) as usize;
                let now = self.counter_time(i);
                self.timers[i].access(now, offset % 32, write)?
            }
            _ => return None,
        };
        self.mmio += 1;
        self.schedule();
        Some(value)
    }
}
