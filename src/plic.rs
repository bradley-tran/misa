//! One wired interrupt source in one supervisor context. Other lines
//! are hardwired to zero. Keep the RV32 checkpoint representation stable.
use crate::abi::SEIE;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
#[cfg_attr(misa_host, derive(serde::Serialize, serde::Deserialize))]
pub struct Plic<const SOURCE: u32, const CONTEXT: u32> {
    priority: u32,
    enable: bool,
    threshold: u32,
    pending: bool,
    claimed: bool,
}

impl<const SOURCE: u32, const CONTEXT: u32> Plic<SOURCE, CONTEXT> {
    const PRIORITY: u32 = SOURCE * 4;
    const ENABLE: u32 = 0x2000 + CONTEXT * 0x80;
    const THRESHOLD: u32 = 0x200000 + CONTEXT * 0x1000;
    const CLAIM: u32 = Self::THRESHOLD + 4;

    pub fn valid(&self) -> bool {
        self.priority <= 7 && self.threshold <= 7
    }

    pub fn access(&mut self, offset: u32, write: Option<u32>) -> u32 {
        match (offset, write) {
            (_, None) if offset == Self::PRIORITY => return self.priority,
            (_, Some(v)) if offset == Self::PRIORITY => self.priority = v & 7,
            (0x1000, None) => return u32::from(self.pending) << SOURCE,
            (_, None) if offset == Self::ENABLE => return u32::from(self.enable) << SOURCE,
            (_, Some(v)) if offset == Self::ENABLE => self.enable = v & (1 << SOURCE) != 0,
            (_, None) if offset == Self::THRESHOLD => return self.threshold,
            (_, Some(v)) if offset == Self::THRESHOLD => self.threshold = v & 7,
            // Claim ignores the notification threshold.
            (_, None)
                if offset == Self::CLAIM && self.pending && self.enable && self.priority > 0 =>
            {
                self.pending = false;
                self.claimed = true;
                return SOURCE;
            }
            (_, Some(id)) if offset == Self::CLAIM && id == SOURCE && self.enable => {
                self.claimed = false
            }
            _ => {}
        }
        0
    }

    pub fn update(&mut self, line: bool) -> u32 {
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
