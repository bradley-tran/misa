//! One level-triggered virtio-blk interrupt, routed via RV32 PLIC or ARM VIC.
//! The VP is stopped during MMIO, including the entire synchronous DMA.
use crate::abi::*;
use std::fs::File;

mod block;
pub use block::{Block, DISK_BYTES};

#[derive(Default)]
struct Plic {
    priority: u32,
    enable: bool,
    threshold: u32,
    pending: bool,
    claimed: bool,
}

impl Plic {
    fn access(&mut self, offset: u32, write: Option<u32>) -> u32 {
        match (offset, write) {
            (4, None) => return self.priority,
            (4, Some(v)) => self.priority = v & 7,
            (0x1000, None) => return u32::from(self.pending) << 1,
            (0x2000, None) => return u32::from(self.enable) << 1,
            (0x2000, Some(v)) => self.enable = v & 2 != 0,
            (0x200000, None) => return self.threshold,
            (0x200000, Some(v)) => self.threshold = v & 7,
            // Claim ignores the notification threshold.
            (0x200004, None) if self.pending && self.enable && self.priority > 0 => {
                self.pending = false;
                self.claimed = true;
                return 1;
            }
            (0x200004, Some(1)) if self.enable => self.claimed = false,
            _ => {}
        }
        0
    }

    fn update(&mut self, line: bool) -> u32 {
        // Once latched, a request stays pending until claimed. The gateway
        // samples the device again only after the matching completion.
        self.pending |= line && !self.claimed;
        if self.pending && self.enable && self.priority > self.threshold {
            SEIE
        } else {
            0
        }
    }
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Counts {
    pub mmio: u64,
    pub reads: u64,
    pub writes: u64,
    pub read_bytes: u64,
    pub written_bytes: u64,
    pub flushes: u64,
    pub errors: u64,
}

#[derive(Default)]
pub struct Devices {
    plic: Plic,
    block: block::Block,
    pub counts: Counts,
}

impl Devices {
    pub fn complete(
        &mut self,
        cpu: &mut Cpu,
        ram: &mut [u8],
        disk: &mut File,
    ) -> Result<(), String> {
        let pa = cpu.mmio_pa;
        let word = cpu.mmio_word;
        let write = match word & 0x707f {
            0x2003 => None,
            0x2023 => Some(cpu.x[(word >> 20 & 31) as usize]),
            _ => return Err(format!("invalid MMIO instruction {word:#x}")),
        };
        self.counts.mmio += 1;
        let value = if (PLIC..PLIC + PLIC_SIZE).contains(&pa) {
            self.plic.access(pa - PLIC, write)
        } else if (VIRTIO..VIRTIO + PAGE as u32).contains(&pa) {
            self.block
                .access(pa - VIRTIO, write, ram, disk, &mut self.counts)?
        } else {
            return Err(format!("invalid MMIO address {pa:#x}"));
        };
        cpu.external_pending = self.plic.update(self.block.irq);
        let rd = (word >> 7 & 31) as usize;
        if write.is_some() {
            cpu.reservation = 0;
        } else if rd != 0 {
            cpu.x[rd] = value;
        }
        cpu.pc = cpu.pc.wrapping_add(4);
        Ok(())
    }
}

#[cfg(test)]
pub(crate) fn scratch() -> File {
    use std::{
        os::windows::fs::OpenOptionsExt,
        sync::atomic::{AtomicUsize, Ordering},
    };
    static ID: AtomicUsize = AtomicUsize::new(0);
    let name = format!(
        "misa-test-{}-{}",
        std::process::id(),
        ID.fetch_add(1, Ordering::Relaxed)
    );
    File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .custom_flags(0x04000000) // FILE_FLAG_DELETE_ON_CLOSE
        .open(std::env::temp_dir().join(name))
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_masks_claims_and_reasserts_until_acknowledged() {
        let mut p = Plic::default();
        assert_eq!(p.update(true), 0);
        assert_eq!(p.access(0x1000, None), 2);
        p.access(4, Some(1));
        p.access(0x2000, Some(2));
        p.access(0x200000, Some(1));
        assert_eq!(p.update(true), 0);
        p.access(0x200000, Some(0));
        assert_eq!(p.update(true), SEIE);
        assert_eq!(p.access(0x200004, None), 1);
        assert_eq!(p.update(true), 0);
        assert_eq!(p.access(0x200004, None), 0);
        p.access(0x200004, Some(1));
        assert_eq!(p.update(true), SEIE);
        assert_eq!(p.access(0x200004, None), 1);
        p.access(0x200004, Some(1));
        assert_eq!(p.update(false), 0);
    }
}
