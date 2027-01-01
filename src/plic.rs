//! Each PLIC gateway tracks one wired source in a supervisor context.
//! Pair the RV64 gateways without changing the RV32 checkpoint format.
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

    fn claim_priority(&self) -> u32 {
        if self.pending && self.enable {
            self.priority
        } else {
            0
        }
    }

    // Each gateway holds its own source state. Enable and threshold writes
    // reach both. A claim consumes only the winner, even at equal priority.
    pub fn access_pair<const OTHER: u32>(
        &mut self,
        other: &mut Plic<OTHER, CONTEXT>,
        offset: u32,
        write: Option<u32>,
    ) -> u32 {
        if offset == Self::CLAIM && write.is_none() {
            let left = self.claim_priority();
            let right = other.claim_priority();
            return if left > right || (left == right && SOURCE < OTHER) {
                self.access(offset, None)
            } else {
                other.access(offset, None)
            };
        }
        self.access(offset, write) | other.access(offset, write)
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
            (_, None) if offset == Self::CLAIM && self.claim_priority() > 0 => {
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
