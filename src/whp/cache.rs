//! Host-side storage shared by the RV32 and ARM translators. Both arenas
//! are append-only. Only the stopped VP's host can publish or recycle code.
use super::*;
use std::ops::Range;

pub(crate) struct CodeCache {
    index: Option<(usize, CacheLayout)>,
    base: usize,
    capacity: usize,
    next: usize,
    source: usize,
    pub flushes: usize,
    pub source_flushes: usize,
    pub replacements: usize,
}

impl CodeCache {
    // Classic code follows any permanent entry, trap and leave stubs.
    pub fn new(mode: CacheMode, ram_bytes: usize, first_free: usize) -> Self {
        let index = mode.layout().map(|layout| (RAM + ram_bytes, layout));
        let (base, capacity) = match index {
            Some((i, layout)) => (i + layout.code_offset(), layout.code),
            None => (first_free, SHADOW - first_free),
        };
        Self {
            index,
            base,
            capacity,
            next: 0,
            source: 0,
            flushes: 0,
            source_flushes: 0,
            replacements: 0,
        }
    }

    pub fn reuse(&self) -> bool {
        self.index.is_some()
    }

    #[cfg(test)]
    pub fn exhaust(&mut self, code: bool) {
        if code {
            self.next = self.capacity;
        } else {
            self.source = self.index.unwrap().1.source;
        }
    }

    // An empty RAM range requests L1-only publication, e.g. a split Thumb call.
    pub fn install(
        &mut self,
        mem: &mut [u8],
        key: u64,
        code: &[u8],
        snapshot: Range<usize>,
    ) -> Result<(), String> {
        if code.len() > self.capacity {
            return Err("translated block exceeds code cache".into());
        }
        let bytes = snapshot.len();
        let padded = bytes.next_multiple_of(4);
        let code_full = self.next + code.len() > self.capacity;
        if code_full
            || self
                .index
                .is_some_and(|(_, l)| self.source + padded > l.source)
        {
            mem[DISPATCH_TABLE..DISPATCH_TABLE + DISPATCH_SLOTS * SLOT_SIZE].fill(0);
            if let Some((index, layout)) = self.index {
                mem[index..index + layout.index()].fill(0);
            }
            // Count a simultaneous overflow once, as code pressure.
            self.source_flushes += usize::from(!code_full);
            self.next = 0;
            self.source = 0;
            self.flushes += 1;
        }
        let entry = self.base + self.next;
        mem[entry..entry + code.len()].copy_from_slice(code);
        if let Some((index, layout)) = self.index
            && bytes != 0
        {
            let pc = u32::try_from(key).expect("Linux dispatch key exceeds 32 bits");
            let block = CachedBlock {
                pc,
                code: self.next as u32,
                source: self.source as u32,
                bytes: bytes as u32,
            };
            debug_assert!(block.matches(pc) || block.matches_arm(pc, layout));
            assert!(RAM + snapshot.end <= index);
            mem.copy_within(
                RAM + snapshot.start..RAM + snapshot.end,
                index + layout.index() + self.source,
            );
            let stride = layout.ways * size_of::<CachedBlock>();
            let at = index + CachedBlock::slot(pc) * stride;
            // SAFETY: CachedBlock is four u32s without padding. The VP is
            // stopped and has only a read-only mapping of the index.
            let (_, set, _) = unsafe { mem[at..at + stride].align_to_mut::<CachedBlock>() };
            assert_eq!(set.len(), layout.ways);
            // Entries are packed oldest first. Replacing the source at the
            // same PC leaves its FIFO position unchanged.
            if let Some(slot) = set.iter_mut().find(|s| s.bytes == 0 || s.pc == pc) {
                *slot = block;
            } else {
                set.rotate_left(1);
                set[layout.ways - 1] = block;
                self.replacements += 1;
            }
            self.source += padded;
        }
        publish(mem, key, (HIGH + entry) as u64);
        self.next += code.len();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn either_full_arena_discards_both_levels_before_reuse() {
        let index = RAM + RAM_SIZE;
        let mut backing = vec![0u32; (index + L2_SIZE) / 4];
        let mem = object::pod::bytes_of_slice_mut(&mut backing);
        for code_full in [true, false] {
            let mut cache = CodeCache::new(CacheMode::Reuse, RAM_SIZE, CODE_CACHE);
            cache.next = if code_full { L2_CODE - 1 } else { 0 };
            cache.source = if code_full { 0 } else { L2_SOURCE - 4 };
            mem[RAM..RAM + 8].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
            cache.install(mem, 0, &[0x90], 0..4).unwrap();
            assert_eq!(cache.flushes, 0);
            assert_ne!(
                &mem[DISPATCH_TABLE..DISPATCH_TABLE + SLOT_SIZE],
                &[0; SLOT_SIZE]
            );
            assert_ne!(&mem[index..index + 16], &[0; 16]);
            cache.install(mem, 4, &[0xcc], 4..8).unwrap();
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
