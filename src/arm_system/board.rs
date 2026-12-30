//! Versatile/PB subset. Device time advances on block dispatch and idle wakeup.
//! All fields live in the partition's state page, separate from guest RAM.
pub const RAM_BYTES: u32 = 128 << 20;
pub const SYS: u32 = 0x1000_0000;
pub const VIC: u32 = 0x1014_0000;
pub const SCTL: u32 = 0x101e_0000;
pub const TIMER: u32 = 0x101e_2000;
pub const UART: u32 = 0x101f_1000;
pub const UART_LINE: u32 = 1 << 12;
pub const BLOCK_IRQ: u32 = 13;
pub const BLOCK_LINE: u32 = 1 << BLOCK_IRQ;
pub const POWEROFF: u32 = 0x1fc;
pub const TIMER_LINE: u32 = 1 << 4;
pub const TIMEBASE: u32 = 1_000_000;
// Leave room for writes in the rest of the current translated block.
pub const BUFFER_LIMIT: u32 = 768;
const ENABLE: u32 = 128;
const PERIODIC: u32 = 64;
const INT_ENABLE: u32 = 32;
const ONE_SHOT: u32 = 1;

#[repr(C)]
#[derive(Default, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(misa_host, derive(serde::Serialize, serde::Deserialize))]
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

const RX: u32 = 1 << 4;
const TX: u32 = 1 << 5;
const RT: u32 = 1 << 6;

// PL011 programmed I/O. Output drains immediately. Input is staged by
// the host only while the VP is stopped, with excess bytes kept on the host.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(misa_host, derive(serde::Serialize, serde::Deserialize))]
struct Uart {
    fifo: [u8; 16],
    head: u32,
    len: u32,
    ibrd: u32,
    fbrd: u32,
    lcrh: u32,
    cr: u32,
    ifls: u32,
    mask: u32,
    raw: u32,
    timeout: u64,
}

impl Uart {
    fn capacity(&self) -> u32 {
        if self.lcrh & 16 == 0 { 1 } else { 16 }
    }

    fn threshold(&self) -> u32 {
        if self.capacity() == 1 {
            return 1;
        }
        match self.ifls >> 3 & 7 {
            0 => 2,
            1 => 4,
            3 => 12,
            4 => 14,
            _ => 8,
        }
    }

    fn restart_timeout(&mut self, now: u64) {
        self.raw &= !RT;
        // 32 serial bits at UARTCLK / (16 * (IBRD + FBRD/64)), 24 MHz.
        let divisor = u64::from(64 * self.ibrd + self.fbrd);
        self.timeout = now + divisor.div_ceil(3).max(1);
    }

    fn access(&mut self, now: u64, offset: u32, write: Option<u32>) -> Option<u32> {
        match (offset, write) {
            (0, None) if self.len != 0 => {
                let byte = self.fifo[(self.head & 15) as usize];
                self.head = (self.head + 1) & 15;
                self.len -= 1;
                if self.len < self.threshold() {
                    self.raw &= !RX;
                }
                self.restart_timeout(now);
                return Some(byte.into());
            }
            (0, None) | (4, _) | (0x48, _) => {} // no errors or DMA
            (0x18, None) => {
                return Some(
                    0x80 | if self.len == 0 {
                        0x10
                    } else if self.len >= self.capacity() {
                        0x40
                    } else {
                        0
                    },
                );
            }
            (0x24, None) => return Some(self.ibrd),
            (0x24, Some(v)) => self.ibrd = v & 0xffff,
            (0x28, None) => return Some(self.fbrd),
            (0x28, Some(v)) => self.fbrd = v & 63,
            (0x2c, None) => return Some(self.lcrh),
            (0x2c, Some(v)) => self.lcrh = v & 255,
            (0x30, None) => return Some(self.cr),
            (0x30, Some(v)) => self.cr = v & 0xffff,
            (0x34, None) => return Some(self.ifls),
            (0x34, Some(v)) => self.ifls = v & 63,
            (0x38, None) => return Some(self.mask),
            (0x38, Some(v)) => self.mask = v & 0x7ff,
            (0x3c, None) => return Some(self.raw),
            (0x40, None) => return Some(self.raw & self.mask),
            (0x44, Some(v)) => {
                self.raw &= !v;
                if v & RT != 0 {
                    self.restart_timeout(now);
                }
            }
            (0x44, None) => {}
            _ => return None,
        }
        Some(0)
    }
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(misa_host, derive(serde::Serialize, serde::Deserialize))]
pub struct Board {
    pub ram_bytes: u32,
    pub ticks: u64,
    pub deadline: u64,
    pub irq_tick: u64,
    pub idle_ticks: u64,
    pub interrupts: u64,
    pub uart_interrupts: u64,
    pub block_interrupts: u64,
    pub disk: u32,
    pub block_store: u32,
    block_line: u32,
    pub rx_bytes: u64,
    pub event: u32,
    pub poweroff: u32,
    pub reboot: u32,
    unlocked: u32,
    pub session: u32,
    pub more_input: u32,
    uart: Uart,
    pub acks: u32,
    pub interrupted_pc: u32,
    pub ack_pc: u32,
    pub fetch_va: u32,
    pub fetch_pa: u32,
    pub mmio: u64,
    pub last_pa: u32,
    pub exceptions: u32,
    pub prefetch_aborts: u64,
    pub data_aborts: u64,
    pub fault_pc: u32,
    pub fault_kind: u32,
    pub fault_word: u32,
    pub undefined: u32,
    pub undefined_pc: u32,
    pub undefined_word: u32,
    pub data: u32,
    pub used: u32,
    // Checkpoints are taken only after the stopped VP's serial buffer drains.
    #[cfg_attr(misa_host, serde(skip, default = "empty_serial"))]
    pub serial: [u8; 1024],
    select: u32,
    enable: u32,
    soft: u32,
    sctl: u32,
    timers: [Counter; 2],
    delivered: u32,
}

#[cfg(misa_host)]
fn empty_serial() -> [u8; 1024] {
    [0; 1024]
}

impl Board {
    #[cfg(misa_host)]
    pub fn valid_checkpoint(&self) -> bool {
        self.ram_bytes == RAM_BYTES
            && self.session == 1
            && self.disk == 1
            && self.used == 0
            && self.event == 0
            && self.reboot == 0
            && self.poweroff == 0
            && self.uart.head < 16
            && self.uart.len <= 16
            && self.more_input <= 1
            && matches!(self.block_line, 0 | BLOCK_LINE)
            && self.idle_ticks <= self.ticks
            && self.timers.iter().all(|timer| timer.pending <= 1)
    }

    pub fn fault(&mut self, pc: u32, kind: u32, word: u32) {
        if self.exceptions == 0 {
            self.fault_pc = pc;
            self.fault_kind = kind;
            self.fault_word = word;
        }
        // The first fault can be an ordinary demand page fault. Preserve
        // the first rejected instruction separately for userspace diagnosis.
        if kind == super::INSTRUCTION_FAULT {
            if self.undefined == 0 {
                self.undefined_pc = pc;
                self.undefined_word = word;
            }
            self.undefined += 1;
        }
        self.exceptions += 1;
    }

    pub fn start(&mut self) {
        self.ram_bytes = RAM_BYTES;
        self.uart.cr = 0x300;
        self.uart.ifls = 0x12;
        self.deadline = u64::MAX;
    }

    // Only start a fresh batch when Linux has consumed the previous one.
    // Translation exits vary by backend and must not refill a partial FIFO.
    pub fn input_ready(&self) -> bool {
        self.uart.len == 0 && self.uart.cr & 0x201 == 0x201
    }

    pub fn receive(&mut self, byte: u8) -> bool {
        let u = &mut self.uart;
        if u.cr & 0x201 != 0x201 || u.len >= u.capacity() {
            return false;
        }
        u.fifo[((u.head + u.len) & 15) as usize] = byte;
        u.len += 1;
        if u.len == u.threshold() {
            u.raw |= RX;
        }
        u.restart_timeout(self.ticks);
        self.advance();
        self.schedule();
        true
    }

    // IRQ masking in CPSR delays exception entry, not wakeup. Do not
    // skip a pending source or invent ticks when no wakeup is scheduled.
    pub fn wait(&mut self) {
        if self.used != 0 {
            self.event = 1;
        }
        if self.deadline > self.ticks && self.deadline != u64::MAX {
            self.idle_ticks += self.deadline - self.ticks;
            self.ticks = self.deadline;
            self.advance();
            self.schedule();
        }
    }

    pub fn block_irq(&mut self, asserted: bool) {
        self.block_line = if asserted { BLOCK_LINE } else { 0 };
        self.schedule();
    }

    fn lines(&self) -> u32 {
        let timer = self
            .timers
            .iter()
            .any(|t| t.pending != 0 && t.control & INT_ENABLE != 0);
        let uart = self.uart.raw & self.uart.mask != 0;
        self.soft
            | self.block_line
            | (if timer { TIMER_LINE } else { 0 })
            | (if uart { UART_LINE } else { 0 })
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
        if mask & UART_LINE != 0 && self.uart.mask & RT != 0 && self.uart.len != 0 {
            self.deadline = self.uart.timeout;
        }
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
        if self.uart.len != 0 && self.ticks >= self.uart.timeout {
            self.uart.raw |= RT;
        }
        for i in 0..self.timers.len() {
            let now = self.counter_time(i);
            self.timers[i].update(now);
        }
    }

    pub fn irq(&mut self, pc: u32) {
        self.advance();
        let enabled = self.enable & !self.select;
        if self.block_line & enabled != 0 {
            self.block_interrupts += 1;
        }
        if self.uart.raw & self.uart.mask != 0 && enabled & UART_LINE != 0 {
            self.uart_interrupts += 1;
        }
        if self.timers[0].pending != 0
            && self.timers[0].control & INT_ENABLE != 0
            && enabled & TIMER_LINE != 0
        {
            self.interrupted_pc = pc;
            self.irq_tick = self.ticks;
            self.interrupts += 1;
            self.delivered = 1;
        }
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
            // Linux's arm-versatile-reboot driver unlocks SYS_RESETCTL,
            // updates bits 8 and 2:0, then locks it again.
            (SYS, 0x20, Some(v)) => {
                self.unlocked = u32::from(v == 0xa05f);
                0
            }
            (SYS, 0x40, None) => 0,
            (SYS, 0x40, Some(v)) => {
                if self.unlocked != 0 && v & 0x107 == 0x105 {
                    self.reboot = 1;
                    self.event = 1;
                }
                0
            }
            (SYS, POWEROFF, None) => self.poweroff,
            (SYS, POWEROFF, Some(1)) => {
                self.poweroff = 1;
                self.event = 1;
                0
            }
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
                self.uart.raw |= TX;
                if self.session != 0 && v as u8 == b'\n' {
                    self.event = 1;
                }
                0
            }
            (UART, 0..=0x48, _) => {
                let received = offset == 0 && self.uart.len != 0;
                let v = self.uart.access(self.ticks, offset, write)?;
                if received {
                    self.rx_bytes += 1;
                    if self.uart.len == 0 && self.more_input != 0 {
                        self.event = 1;
                    }
                }
                v
            }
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
                    if self.acks == 1 {
                        self.event = 1;
                    }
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
