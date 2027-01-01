//! NS16550A with a one-byte receive trigger. Transmission completes immediately. THRE is
//! latched on enable or transmit, and acknowledged by reading the IIR.
use crate::{
    devices::{Block, Console, Counts},
    plic::Plic,
    sv39::{self, Context},
};

use std::collections::VecDeque;

#[derive(Default, Debug, Clone, PartialEq, Eq)]
struct Uart {
    divisor: [u8; 2],
    ier: u8,
    lcr: u8,
    mcr: u8,
    scratch: u8,
    fifo: bool,
    thre: bool,
    rx: VecDeque<u8>,
}

impl Uart {
    fn push(&mut self, byte: u8) -> bool {
        let capacity = if self.fifo { 16 } else { 1 };
        if self.rx.len() == capacity {
            return false;
        }
        self.rx.push_back(byte);
        true
    }

    fn receive_irq(&self) -> bool {
        self.ier & 1 != 0 && !self.rx.is_empty()
    }

    fn access(&mut self, reg: usize, write: Option<u8>, out: &mut Vec<u8>) -> u8 {
        if self.lcr & 0x80 != 0 && reg < 2 {
            if let Some(v) = write {
                self.divisor[reg] = v;
            }
            return self.divisor[reg];
        }
        match (reg, write) {
            (0, None) => return self.rx.pop_front().unwrap_or(0),
            (0, Some(v)) => {
                out.push(v);
                self.thre = self.ier & 2 != 0;
            }
            (1, Some(v)) => {
                if (self.ier ^ v) & 2 != 0 {
                    self.thre = v & 2 != 0;
                }
                self.ier = v & 15;
            }
            (1, None) => return self.ier,
            (2, Some(v)) => {
                if v & 2 != 0 || self.fifo != (v & 1 != 0) {
                    self.rx.clear();
                }
                self.fifo = v & 1 != 0;
            }
            (2, None) => {
                let status = if self.receive_irq() {
                    4
                } else if std::mem::take(&mut self.thre) {
                    2
                } else {
                    1
                };
                return status | if self.fifo { 0xc0 } else { 0 };
            }
            (3, Some(v)) => self.lcr = v,
            (3, None) => return self.lcr,
            (4, Some(v)) => self.mcr = v & 31,
            (4, None) => return self.mcr,
            (5, None) => return 0x60 | u8::from(!self.rx.is_empty()), // THR and shift register empty
            (6, None) => return 0xb0,                                 // CTS, DSR, carrier
            (7, Some(v)) => self.scratch = v,
            (7, None) => return self.scratch,
            _ => {}
        }
        0
    }
}

#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct Devices {
    uart: Uart,
    plic: Plic<{ sv39::UART_IRQ }, 1>,
    disk_plic: Plic<{ sv39::BLOCK_IRQ }, 1>,
    pub block: Block,
    pub counts: Counts,
    pub rx_bytes: u64,
    pub uart_accesses: u64,
    pub uart_bytes: u64,
    pub plic_accesses: u64,
}

impl Devices {
    pub fn feed(&mut self, ctx: &mut Context, console: &mut Console) {
        console.feed(|byte| self.uart.push(byte));
        self.update(ctx);
    }

    fn update(&mut self, ctx: &mut Context) {
        let irq = self.plic.update(self.uart.thre || self.uart.receive_irq())
            | self.disk_plic.update(self.block.irq);
        ctx.sys.pending = (ctx.sys.pending & !sv39::SEIP) | u64::from(irq);
    }

    pub fn complete(&mut self, ctx: &mut Context, out: &mut Vec<u8>, block_value: Option<u32>) {
        out.clear();
        let t = ctx.transfer;
        let pa = u64::from(ctx.mmio_pa);
        let reg = t.reg as usize;
        let write = (t.store != 0).then_some(ctx.x[reg] as u32);
        let value = if let Some(value) = block_value {
            value
        } else if pa >= sv39::UART_BASE {
            let queued = self.uart.rx.len();
            self.uart_accesses += 1;
            let val =
                self.uart
                    .access((pa - sv39::UART_BASE) as usize, write.map(|v| v as u8), out);
            self.rx_bytes += u64::from(pa == sv39::UART_BASE && queued > self.uart.rx.len());
            self.uart_bytes += out.len() as u64;
            u32::from(val)
        } else {
            self.plic_accesses += 1;
            let reg = (pa - sv39::PLIC_BASE) as u32;
            if ctx.sys.config.disk != 0 {
                self.plic.access_pair(&mut self.disk_plic, reg, write)
            } else {
                self.plic.access(reg, write)
            }
        };
        self.update(ctx);
        if write.is_some() {
            ctx.reservation = 0;
        } else if reg != 0 {
            ctx.x[reg] = match t.funct {
                0 => value as i8 as u64,
                2 => value as i32 as u64,
                _ => value.into(),
            };
        }
        ctx.exec.key = ctx.exec.key.wrapping_add(t.len.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receive_backpressure_reset_and_interrupt_priority() {
        let mut d = Devices::default();
        let mut c = Context::default();
        let mut console = Console::default();
        let mut out = Vec::new();
        console.enqueue(b"abcdefghijklmnopqr").unwrap();
        d.uart.access(1, Some(3), &mut out);
        d.feed(&mut c, &mut console);
        assert_eq!(d.uart.rx.len(), 1);
        assert_eq!(d.uart.access(5, None, &mut out), 0x61);
        assert_eq!(d.uart.access(2, None, &mut out), 4);
        assert_eq!(d.uart.access(0, None, &mut out), b'a');
        assert_eq!(d.uart.access(2, None, &mut out), 2);
        d.uart.access(2, Some(1), &mut out);
        d.feed(&mut c, &mut console);
        assert_eq!(console.input.len(), 1);
        assert_eq!(d.uart.access(2, None, &mut out), 0xc4);
        for byte in b"bcdefghijklmnopqr" {
            assert_eq!(d.uart.access(0, None, &mut out), *byte);
            d.feed(&mut c, &mut console);
        }
        assert_eq!(d.uart.access(5, None, &mut out), 0x60);
        assert!(d.uart.push(42));
        d.uart.access(2, Some(3), &mut out);
        assert_eq!(d.uart.access(2, None, &mut out), 0xc1);
        assert_eq!(d.uart.rx.len(), 0);
    }

    #[test]
    fn uart_and_disk_compete_and_reassert_independently() {
        let mut d = Devices::default();
        let mut c = Context::default();
        c.sys.config.disk = 1;
        c.sys.pending = sv39::SSIP;
        let mut io = |reg: u32, write: Option<u32>, rx: bool, disk: bool| {
            d.uart.ier = 1;
            d.uart.rx.resize(usize::from(rx), 0);
            d.block.irq = disk;
            c.mmio_pa = sv39::PLIC_BASE as u32 + reg;
            c.transfer = sv39::Transfer {
                reg: 1,
                funct: 2,
                len: 4,
                store: write.is_some().into(),
            };
            c.x[1] = write.unwrap_or(0).into();
            d.complete(&mut c, &mut Vec::new(), None);
            assert_ne!(c.sys.pending & sv39::SSIP, 0);
            (c.x[1], c.sys.pending & sv39::SEIP != 0)
        };
        let claim = 0x201004;
        io(4, Some(2), false, false);
        io(40, Some(3), false, false);
        io(0x2080, Some(0x402), true, true);
        assert_eq!(io(0x1000, None, true, true), (0x402, true));
        assert_eq!(io(claim, None, true, true), (10, true));
        assert_eq!(io(claim, None, true, true), (1, false));
        assert_eq!(io(claim, None, true, true), (0, false));
        io(claim, Some(10), true, true);
        io(claim, Some(1), true, true);
        io(40, Some(2), true, true);
        assert_eq!(io(0x201000, Some(2), true, true), (2, false));
        assert_eq!(io(claim, None, false, false), (1, false));
        assert_eq!(io(claim, None, false, false), (10, false));
    }

    #[test]
    fn input_wakes_a_waiting_hart_before_the_timer_deadline() {
        let mut d = Devices::default();
        d.plic.access(40, Some(1));
        d.plic.access(0x2080, Some(1 << 10));
        d.uart.ier = 1;
        let mut c = Context::default();
        c.sys.config = sv39::Config::SBI;
        c.sys.sie = sv39::SEIP | 32;
        c.sys.deadline = 900;
        let mut console = Console::default();
        console.enqueue(b"x").unwrap();
        d.feed(&mut c, &mut console);
        assert_eq!(c.sys.pending, sv39::SEIP);
        crate::rv64::supervisor::execute(&mut c, 0x1050_0073).unwrap();
        assert_eq!((c.sys.time, c.sys.idle_ticks), (0, 0));
    }

    #[test]
    fn divisor_fifo_and_transmit_interrupt() {
        let mut uart = Uart::default();
        let mut log = Vec::new();
        uart.access(3, Some(0x80), &mut log);
        uart.access(0, Some(2), &mut log);
        uart.access(1, Some(1), &mut log);
        assert_eq!(uart.access(0, None, &mut log), 2);
        assert_eq!(uart.access(1, None, &mut log), 1);
        assert!(log.is_empty());
        uart.access(3, Some(3), &mut log);
        uart.access(2, Some(7), &mut log);
        assert_eq!(uart.access(2, None, &mut log), 0xc1);
        uart.access(1, Some(2), &mut log);
        assert!(uart.thre);
        assert_eq!(uart.access(2, None, &mut log), 0xc2);
        assert!(!uart.thre);
        uart.access(0, Some(b'A'), &mut log);
        assert!(uart.thre);
        assert_eq!(log, b"A");
        assert_eq!(uart.access(5, None, &mut log), 0x60);
    }

    #[test]
    fn uart_gateway_stays_latched_until_claim_and_completion() {
        let mut devices = Devices::default();
        let mut c = Context::default();
        c.sys.pending = sv39::SSIP;
        let mut io = |addr: u64, write: Option<u64>| {
            c.mmio_pa = addr as u32;
            c.transfer = sv39::Transfer {
                reg: 7,
                funct: if addr >= sv39::UART_BASE { 0 } else { 2 },
                len: 4,
                store: u8::from(write.is_some()),
            };
            c.x[7] = write.unwrap_or(0);
            devices.complete(&mut c, &mut Vec::new(), None);
            (c.x[7], c.sys.pending)
        };
        let p = sv39::PLIC_BASE;
        let u = sv39::UART_BASE;
        let both = sv39::SSIP | sv39::SEIP;
        io(p + 40, Some(1));
        io(p + 0x2080, Some(1 << 10));
        assert_eq!(io(u + 1, Some(2)).1, both);
        assert_eq!(io(p + 0x200004, None), (0, both)); // inactive context
        assert_eq!(io(p + 0x201004, None), (10, sv39::SSIP));
        assert_eq!(io(p + 0x201004, Some(10)).1, both);
        assert_eq!(io(u + 2, None), (2, both));
        assert_eq!(io(p + 0x201004, None), (10, sv39::SSIP));
        assert_eq!(io(p + 0x201004, Some(10)).1, sv39::SSIP);
    }
}
