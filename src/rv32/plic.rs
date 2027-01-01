//! The RV32 PLIC routes the single virtio block interrupt to the supervisor.
use crate::{
    abi::*,
    devices::{Block, Counts},
};
use std::fs::File;

type Plic = crate::plic::Plic<{ Rv32Config::BLOCK_IRQ }, 0>;

#[derive(Default, Clone, PartialEq, Eq)]
#[cfg_attr(misa_host, derive(serde::Serialize, serde::Deserialize))]
pub struct Devices {
    plic: Plic,
    block: Block,
    pub counts: Counts,
}

impl Devices {
    pub fn valid(&self, bytes: usize) -> bool {
        self.plic.valid() && self.block.valid(bytes)
    }

    pub fn complete(
        &mut self,
        cpu: &mut Cpu,
        ram: &mut [u8],
        writes: &mut crate::whp::dirty::Writes,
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
        let value = match cpu.config.mmio(pa as usize) {
            Some(Rv32Mmio::Plic(reg)) => self.plic.access(reg, write),
            Some(Rv32Mmio::Block(reg)) => {
                self.block
                    .access(reg, write, (0, ram), disk, &mut self.counts, writes)?
            }
            None => return Err(format!("invalid MMIO address {pa:#x}")),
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
