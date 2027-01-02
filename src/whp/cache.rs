//! Host-side storage shared by the RISC-V and ARM translators. Both arenas
//! are append-only. Only the stopped VP's host can publish or recycle code.
use super::*;
use std::ops::Range;

pub(crate) enum Snapshot {
    Narrow(Range<usize>),
    Rv64 {
        range: Range<usize>,
        bare: bool,
        rvc: bool,
    },
}

impl From<Range<usize>> for Snapshot {
    fn from(range: Range<usize>) -> Self {
        Self::Narrow(range)
    }
}

pub(crate) struct CodeCache {
    layout: Option<CacheLayout>,
    base: usize,
    capacity: usize,
    next: usize,
    source: usize,
    entries: usize,
    pub flushes: usize,
    pub source_flushes: usize,
    pub replacements: usize,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct Occupancy {
    pub entries: usize,
    pub source: usize,
    pub code: usize,
}

impl CodeCache {
    // Classic code follows any permanent entry, trap and leave stubs.
    pub fn new(mode: CacheMode, index_gpa: usize, first_free: usize) -> Self {
        let layout = mode.layout();
        let (base, capacity) = match layout {
            Some(l) => (index_gpa + l.code_offset(), l.code),
            None => (first_free, SHADOW - first_free),
        };
        Self {
            layout,
            base,
            capacity,
            next: 0,
            source: 0,
            entries: 0,
            flushes: 0,
            source_flushes: 0,
            replacements: 0,
        }
    }

    pub fn occupancy(&self) -> Occupancy {
        Occupancy {
            entries: self.entries,
            source: self.source,
            code: self.next,
        }
    }

    pub fn reuse(&self) -> bool {
        self.layout.is_some()
    }

    #[cfg(test)]
    pub fn exhaust(&mut self, code: bool) {
        if code {
            self.next = self.capacity;
        } else {
            self.source = self.layout.unwrap().source;
        }
    }

    // An empty RAM range requests L1-only publication, e.g. a split Thumb call.
    pub fn install(
        &mut self,
        (mem, local): (&mut [u8], &mut [u8]),
        key: u64,
        code: &[u8],
        snapshot: impl Into<Snapshot>,
    ) -> Result<(), String> {
        if code.len() > self.capacity {
            return Err("translated block exceeds code cache".into());
        }
        let (snapshot, rv64) = match snapshot.into() {
            Snapshot::Narrow(range) => (range, None),
            Snapshot::Rv64 { range, bare, rvc } => (range, Some((bare, rvc))),
        };
        let bytes = snapshot.len();
        let padded = bytes.next_multiple_of(4);
        let code_full = self.next + code.len() > self.capacity;
        if code_full || self.layout.is_some_and(|l| self.source + padded > l.source) {
            mem[DISPATCH_TABLE..DISPATCH_TABLE + DISPATCH_SLOTS * SLOT_SIZE].fill(0);
            if let Some(layout) = self.layout
                && self.entries != 0
            {
                local[..layout.index()].fill(0);
            }
            // Count a simultaneous overflow once, as code pressure.
            self.source_flushes += usize::from(!code_full);
            self.next = 0;
            self.source = 0;
            self.entries = 0;
            self.flushes += 1;
        }
        let entry = self.base + self.next;
        if let Some(layout) = self.layout {
            let start = layout.code_offset() + self.next;
            local[start..start + code.len()].copy_from_slice(code);
        } else {
            mem[entry..entry + code.len()].copy_from_slice(code);
        }
        if let Some(layout) = self.layout
            && bytes != 0
        {
            let source = layout.index() + self.source;
            local[source..source + bytes].copy_from_slice(&mem[RAM..][snapshot]);
            if let Some((bare, rvc)) = rv64 {
                assert_eq!(layout.ways, 1);
                let block = Rv64Block::new(key, self.next, self.source, bytes, bare, rvc);
                // SAFETY: the stopped VP has only a read-only mapping. Each
                // slot is aligned and every bit pattern is valid.
                let (_, slots, _) = unsafe { local[..layout.index()].align_to_mut::<Rv64Block>() };
                assert_eq!(slots.len(), L2_SLOTS);
                let slot = &mut slots[Rv64Block::slot(key)];
                if slot.bytes() == 0 {
                    self.entries += 1;
                } else if !slot.matches(key, bare, rvc) {
                    self.replacements += 1;
                }
                *slot = block;
            } else {
                self.install_narrow(local, layout, key, bytes);
            }
            self.source += padded;
        }
        publish(mem, key, (HIGH + entry) as u64);
        self.next += code.len();
        Ok(())
    }

    fn install_narrow(&mut self, local: &mut [u8], layout: CacheLayout, key: u64, bytes: usize) {
        let pc = u32::try_from(key).expect("dispatch key exceeds 32 bits");
        let block = CachedBlock {
            pc,
            code: self.next as u32,
            source: self.source as u32,
            bytes: bytes as u32,
        };
        debug_assert!(block.matches(pc) || block.matches_arm(pc, layout));
        let stride = layout.ways * size_of::<CachedBlock>();
        let at = CachedBlock::slot(pc) * stride;
        // SAFETY: CachedBlock is four u32s without padding. The VP is
        // stopped and has only a read-only mapping of the index.
        let (_, set, _) = unsafe { local[at..at + stride].align_to_mut::<CachedBlock>() };
        assert_eq!(set.len(), layout.ways);
        // Entries are packed oldest first. Replacing the source at the
        // same PC leaves its FIFO position unchanged.
        if let Some(slot) = set.iter_mut().find(|s| s.bytes == 0 || s.pc == pc) {
            self.entries += usize::from(slot.bytes == 0);
            *slot = block;
        } else {
            set.rotate_left(1);
            set[layout.ways - 1] = block;
            self.replacements += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rv64_index_replaces_collisions_and_recycles_both_arenas() {
        let index = RAM + RAM_SIZE;
        let mut backing = vec![0u64; (index + L2_SIZE) / 8];
        let mem = object::pod::bytes_of_slice_mut(&mut backing);
        let pc = 0xffff_ffc0_0000_0002;
        let alias = (0..1_000_000u64)
            .map(|n| n * 2)
            .find(|&other| {
                Rv64Block::slot(other) == Rv64Block::slot(pc) && other % (PAGE as u64) < 4092
            })
            .unwrap();
        let at = index + Rv64Block::slot(pc) * 16;
        mem[RAM + 2..RAM + 8].copy_from_slice(&[1, 2, 3, 4, 5, 6]);
        for code in [true, false] {
            let mut cache = CodeCache::new(CacheMode::Reuse, index, CODE_CACHE);
            let source = || Snapshot::Rv64 {
                range: 2..8,
                bare: false,
                rvc: true,
            };
            for key in [pc, pc, alias] {
                cache
                    .install(mem.split_at_mut(index), key, &[0x90], source())
                    .unwrap();
                assert_eq!(&mem[at..at + 8], &key.to_le_bytes());
            }
            assert_eq!(
                cache.occupancy(),
                Occupancy {
                    entries: 1,
                    source: 24,
                    code: 3
                }
            );
            assert_eq!(cache.replacements, 1);
            let start = index + L2_INDEX;
            assert_eq!(&mem[start..start + 8], &[1, 2, 3, 4, 5, 6, 0, 0]);
            cache.exhaust(code);
            cache
                .install(mem.split_at_mut(index), pc + 4, &[0xcc], source())
                .unwrap();
            assert_eq!(
                (cache.flushes, cache.source_flushes),
                (1, usize::from(!code))
            );
            assert_eq!(&mem[at..at + 16], &[0; 16]);
            let slot = dispatch_slot(alias);
            assert_eq!(&mem[slot..slot + 16], &[0; 16]);
        }
    }

    #[test]
    fn either_full_arena_discards_both_levels_before_reuse() {
        let index = RAM + RAM_SIZE;
        let mut backing = vec![0u32; (index + L2_SIZE) / 4];
        let mem = object::pod::bytes_of_slice_mut(&mut backing);
        for code_full in [true, false] {
            let mut cache = CodeCache::new(CacheMode::Reuse, index, CODE_CACHE);
            cache.next = if code_full { L2_CODE - 1 } else { 0 };
            cache.source = if code_full { 0 } else { L2_SOURCE - 4 };
            mem[RAM..RAM + 8].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
            cache
                .install(mem.split_at_mut(index), 0, &[0x90], 0..4)
                .unwrap();
            assert_eq!(cache.flushes, 0);
            assert_ne!(
                &mem[DISPATCH_TABLE..DISPATCH_TABLE + SLOT_SIZE],
                &[0; SLOT_SIZE]
            );
            assert_ne!(&mem[index..index + 16], &[0; 16]);
            cache
                .install(mem.split_at_mut(index), 4, &[0xcc], 4..8)
                .unwrap();
            assert_eq!(
                cache.occupancy(),
                Occupancy {
                    entries: 1,
                    source: 4,
                    code: 1
                }
            );
            assert_eq!((cache.flushes, cache.next, cache.source), (1, 1, 4));
            assert_eq!(
                &mem[DISPATCH_TABLE..DISPATCH_TABLE + SLOT_SIZE],
                &[0; SLOT_SIZE]
            );
            assert_eq!(&mem[index..index + 16], &[0; 16]);
            let source = index + L2_INDEX;
            assert_eq!(&mem[source..source + 4], &[5, 6, 7, 8]);
            assert_eq!(mem[source + L2_SOURCE], 0xcc);
        }
    }
}
