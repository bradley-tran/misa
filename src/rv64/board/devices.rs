//! Output-only NS16550A. Transmission completes immediately. THRE is
//! latched on enable or transmit, and acknowledged by reading the IIR.
use crate::{
    plic::Plic,
    sv39::{self, Context},
};

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
struct Uart {
    divisor: [u8; 2],
    ier: u8,
    lcr: u8,
    mcr: u8,
    scratch: u8,
    fifo: bool,
    thre: bool,
}

impl Uart {
    fn access(&mut self, reg: usize, write: Option<u8>, out: &mut Vec<u8>) -> u8 {
        if self.lcr & 0x80 != 0 && reg < 2 {
            if let Some(v) = write {
                self.divisor[reg] = v;
            }
            return self.divisor[reg];
        }
        match (reg, write) {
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
            (2, Some(v)) => self.fifo = v & 1 != 0,
            (2, None) => {
                let status = if std::mem::take(&mut self.thre) { 2 } else { 1 };
                return status | if self.fifo { 0xc0 } else { 0 };
            }
            (3, Some(v)) => self.lcr = v,
            (3, None) => return self.lcr,
            (4, Some(v)) => self.mcr = v & 31,
            (4, None) => return self.mcr,
            (5, None) => return 0x60, // THR and shift register empty
            (6, None) => return 0xb0, // CTS, DSR, carrier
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
    pub uart_accesses: u64,
    pub uart_bytes: u64,
    pub plic_accesses: u64,
}

impl Devices {
    pub fn complete(&mut self, ctx: &mut Context, out: &mut Vec<u8>) {
        out.clear();
        let t = ctx.transfer;
        let pa = u64::from(ctx.mmio_pa);
        let reg = t.reg as usize;
        let write = (t.store != 0).then_some(ctx.x[reg] as u32);
        let value = if pa >= sv39::UART_BASE {
            self.uart_accesses += 1;
            let val =
                self.uart
                    .access((pa - sv39::UART_BASE) as usize, write.map(|v| v as u8), out);
            self.uart_bytes += out.len() as u64;
            u32::from(val)
        } else {
            self.plic_accesses += 1;
            self.plic.access((pa - sv39::PLIC_BASE) as u32, write)
        };
        ctx.sys.pending =
            (ctx.sys.pending & !sv39::SEIP) | u64::from(self.plic.update(self.uart.thre));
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
            devices.complete(&mut c, &mut Vec::new());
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
