//! Modern virtio-mmio, one split queue, direct descriptors only.
use super::Counts;
use crate::whp::dirty::Writes;
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    ops::Range,
};

pub const DISK_BYTES: u64 = 32 << 20;
const QUEUE_MAX: u32 = 128;
const SEG_MAX: u32 = 32;
const FLUSH: u64 = 1 << 9;
const VERSION_1: u64 = 1 << 32;
const FEATURES: u64 = VERSION_1 | FLUSH | (1 << 2); // SEG_MAX
const DRIVER_OK: u32 = 4;
const FEATURES_OK: u32 = 8;
const IOERR: u8 = 1;
const UNSUPP: u8 = 2;

#[derive(Default, Debug, Clone, PartialEq, Eq)]
#[cfg_attr(misa_host, derive(serde::Serialize, serde::Deserialize))]
pub struct Block {
    device_sel: u32,
    driver_sel: u32,
    driver_features: u64,
    status: u32,
    queue_sel: u32,
    size: u32,
    // Low and high halves of descriptor, available and used addresses.
    addresses: [u32; 6],
    queue: Option<Queue>,
    pub irq: bool,
}

impl Block {
    pub fn valid(&self, bytes: usize) -> bool {
        if self.status > 255
            || (self.status & FEATURES_OK != 0
                && (self.driver_features & !FEATURES != 0 || self.driver_features & VERSION_1 == 0))
        {
            return false;
        }
        let Some(q) = &self.queue else { return true };
        let Ok(mut expected) = Queue::new(self.size, self.addresses, q.base, bytes) else {
            return false;
        };
        expected.index = q.index;
        *q == expected
    }

    pub fn access(
        &mut self,
        reg: u32,
        write: Option<u32>,
        (base, ram): (u64, &mut [u8]),
        disk: &mut File,
        counts: &mut Counts,
        writes: &mut Writes,
    ) -> Result<u32, String> {
        let Some(v) = write else {
            return Ok(match reg {
                0x00 => 0x74726976,
                0x04 | 0x08 => 2, // transport version, device ID
                0x0c => 0x4d495341,
                0x10 if self.device_sel < 2 => (FEATURES >> (32 * self.device_sel)) as u32,
                0x34 if self.queue_sel == 0 => QUEUE_MAX,
                0x44 if self.queue_sel == 0 => u32::from(self.queue.is_some()),
                0x60 => u32::from(self.irq),
                0x70 => self.status,
                0xb0 | 0xb4 => u32::MAX, // no shared memory regions
                0x100 => (DISK_BYTES / 512) as u32,
                0x10c => SEG_MAX,
                _ => 0, // includes capacity high and config generation
            });
        };
        match reg {
            0x14 => self.device_sel = v,
            0x24 => self.driver_sel = v,
            0x20 if self.driver_sel < 2 && self.status & FEATURES_OK == 0 => {
                let shift = 32 * self.driver_sel;
                self.driver_features &= !((u32::MAX as u64) << shift);
                self.driver_features |= (v as u64) << shift;
            }
            0x30 => self.queue_sel = v,
            0x38 if self.queue_sel == 0 && self.queue.is_none() => self.size = v,
            0x44 if self.queue_sel == 0 => {
                if v == 0 {
                    self.queue = None;
                } else if v == 1 && self.queue.is_none() && self.status & FEATURES_OK != 0 {
                    self.queue = Some(Queue::new(self.size, self.addresses, base, ram.len())?);
                }
            }
            0x50 if v == 0
                && self.status & (DRIVER_OK | FEATURES_OK | 0xc0) == DRIVER_OK | FEATURES_OK =>
            {
                let q = self
                    .queue
                    .as_mut()
                    .ok_or("virtio notify without a ready queue")?;
                self.irq |= q.drain(ram, disk, self.driver_features, counts, writes)?;
            }
            0x64 if v & 1 != 0 => self.irq = false,
            0x70 if v == 0 => *self = Self::default(),
            0x70 => {
                self.status = v & 0xff;
                if self.driver_features & !FEATURES != 0 || self.driver_features & VERSION_1 == 0 {
                    self.status &= !FEATURES_OK;
                }
            }
            0x80 | 0x84 | 0x90 | 0x94 | 0xa0 | 0xa4
                if self.queue_sel == 0 && self.queue.is_none() =>
            {
                self.addresses[((reg - 0x80) / 16 * 2 + (reg & 4) / 4) as usize] = v;
            }
            _ => {}
        }
        Ok(0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(misa_host, derive(serde::Serialize, serde::Deserialize))]
struct Queue {
    // Only zero-based machines support serialized checkpoints.
    #[cfg_attr(misa_host, serde(skip))]
    base: u64,
    size: usize,
    desc: Range<usize>,
    avail: Range<usize>,
    used: Range<usize>,
    index: u16,
}

fn dma(start: u64, len: usize, bytes: usize, align: u64) -> Result<Range<usize>, String> {
    if !start.is_multiple_of(align) || start > bytes as u64 || len > bytes - start as usize {
        return Err(format!("invalid virtio DMA {start:#x}+{len:#x}"));
    }
    Ok(start as usize..start as usize + len)
}

fn overlaps(a: &Range<usize>, b: &Range<usize>) -> bool {
    a.start < b.end && b.start < a.end
}

fn half(b: &[u8]) -> u16 {
    u16::from_le_bytes(b[..2].try_into().unwrap())
}
fn word(b: &[u8]) -> u32 {
    u32::from_le_bytes(b[..4].try_into().unwrap())
}
fn long(b: &[u8]) -> u64 {
    u64::from_le_bytes(b[..8].try_into().unwrap())
}

struct Buffer {
    range: Range<usize>,
    writable: bool,
}

impl Queue {
    fn new(size: u32, addresses: [u32; 6], base: u64, bytes: usize) -> Result<Self, String> {
        if !size.is_power_of_two() || size > QUEUE_MAX {
            return Err(format!("invalid virtqueue size {size}"));
        }
        let size = size as usize;
        let addr =
            |i: usize| (addresses[i] as u64 | (addresses[i + 1] as u64) << 32).wrapping_sub(base);
        let desc = dma(addr(0), 16 * size, bytes, 16)?;
        let avail = dma(addr(2), 4 + 2 * size, bytes, 2)?;
        let used = dma(addr(4), 4 + 8 * size, bytes, 4)?;
        if overlaps(&desc, &avail) || overlaps(&desc, &used) || overlaps(&avail, &used) {
            return Err("overlapping virtqueue regions".into());
        }
        Ok(Self {
            base,
            size,
            desc,
            avail,
            used,
            index: 0,
        })
    }

    fn chain(&self, ram: &[u8], mut id: usize) -> Result<Vec<Buffer>, String> {
        let mut buffers = Vec::new();
        loop {
            if id >= self.size || buffers.len() >= self.size.min(SEG_MAX as usize + 2) {
                return Err("invalid or cyclic descriptor chain".into());
            }
            let d = &ram[self.desc.start + 16 * id..][..16];
            let range = dma(
                long(d).wrapping_sub(self.base),
                word(&d[8..]) as usize,
                ram.len(),
                1,
            )?;
            let flags = half(&d[12..]);
            if flags & !3 != 0
                || range.is_empty()
                || [&self.desc, &self.avail, &self.used]
                    .iter()
                    .any(|r| overlaps(&range, r))
                || buffers.iter().any(|b: &Buffer| overlaps(&range, &b.range))
            {
                return Err("invalid or overlapping virtio buffer".into());
            }
            buffers.push(Buffer {
                range,
                writable: flags & 2 != 0,
            });
            if flags & 1 == 0 {
                return Ok(buffers);
            }
            id = half(&d[14..]) as usize;
        }
    }

    fn drain(
        &mut self,
        ram: &mut [u8],
        disk: &mut File,
        features: u64,
        counts: &mut Counts,
        writes: &mut Writes,
    ) -> Result<bool, String> {
        let available = half(&ram[self.avail.start + 2..]).wrapping_sub(self.index) as usize;
        if available > self.size {
            return Err("virtqueue overrun".into());
        }
        for _ in 0..available {
            let slot = self.index as usize % self.size;
            let id = half(&ram[self.avail.start + 4 + 2 * slot..]) as usize;
            let chain = self.chain(ram, id)?;
            let [header, data @ .., status] = chain.as_slice() else {
                return Err("missing virtio request buffers".into());
            };
            if header.writable
                || header.range.len() != 16
                || !status.writable
                || status.range.len() != 1
            {
                return Err("malformed block header or status".into());
            }
            let h = &ram[header.range.clone()];
            let op = word(h);
            let sector = long(&h[8..]);
            let (code, len) =
                match transfer((op, sector), data, ram, disk, features, counts, writes) {
                    Ok(len) => (0, len),
                    Err(code) => {
                        counts.errors += 1;
                        (code, 0)
                    }
                };
            writes.ram.mark(status.range.clone());
            ram[status.range.start] = code;
            let used = self.used.start + 4 + 8 * slot;
            writes.ram.mark(used..used + 8);
            writes.ram.mark(self.used.start + 2..self.used.start + 4);
            ram[used..used + 4].copy_from_slice(&(id as u32).to_le_bytes());
            ram[used + 4..used + 8].copy_from_slice(&(len + 1).to_le_bytes());
            self.index = self.index.wrapping_add(1);
            ram[self.used.start + 2..self.used.start + 4]
                .copy_from_slice(&self.index.to_le_bytes());
        }
        Ok(available != 0 && half(&ram[self.avail.start..]) & 1 == 0)
    }
}

fn transfer(
    (op, sector): (u32, u64),
    data: &[Buffer],
    ram: &mut [u8],
    disk: &mut File,
    features: u64,
    counts: &mut Counts,
    writes: &mut Writes,
) -> Result<u32, u8> {
    let ioerr = |_: io::Error| IOERR;
    if op == 4 && features & FLUSH != 0 {
        if !data.is_empty() || sector != 0 {
            return Err(IOERR);
        }
        disk.sync_all().map_err(ioerr)?;
        counts.flushes += 1;
        return Ok(0);
    }
    if op == 8 {
        // VIRTIO_BLK_T_GET_ID, including a split writable buffer.
        let id = b"Misa virtio disk\0\0\0\0";
        if sector != 0
            || data.iter().any(|b| !b.writable)
            || data.iter().map(|b| b.range.len()).sum::<usize>() != id.len()
        {
            return Err(IOERR);
        }
        let mut pos = 0;
        for d in data {
            let end = pos + d.range.len();
            writes.ram.mark(d.range.clone());
            ram[d.range.clone()].copy_from_slice(&id[pos..end]);
            pos = end;
        }
        return Ok(pos as u32);
    }
    if op > 1 {
        return Err(UNSUPP);
    }
    let read = op == 0;
    let len: u64 = data.iter().map(|d| d.range.len() as u64).sum();
    if len == 0
        || !len.is_multiple_of(512)
        || sector >= DISK_BYTES / 512
        || len > DISK_BYTES - sector * 512
        || data.iter().any(|d| d.writable != read)
        || (features & (1 << 2) == 0 && data.len() > 1)
    {
        return Err(IOERR);
    }
    disk.seek(SeekFrom::Start(sector * 512)).map_err(ioerr)?;
    // Mark before I/O so a partial transfer on error is covered as well.
    if !read {
        let start = sector as usize * 512;
        writes.disk.mark(start..start + len as usize);
    }
    for d in data {
        if read {
            writes.ram.mark(d.range.clone());
            disk.read_exact(&mut ram[d.range.clone()]).map_err(ioerr)?;
        } else {
            disk.write_all(&ram[d.range.clone()]).map_err(ioerr)?;
        }
    }
    if read {
        counts.reads += 1;
        counts.read_bytes += len;
        Ok(len as u32)
    } else {
        if features & FLUSH == 0 {
            disk.sync_all().map_err(ioerr)?;
        }
        counts.writes += 1;
        counts.written_bytes += len;
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const RINGS: [u32; 6] = [0, 0, 128, 0, 160, 0];

    fn descriptor(ram: &mut [u8], id: usize, addr: u64, len: u32, flags: u16, next: u16) {
        let d = &mut ram[16 * id..][..16];
        d[..8].copy_from_slice(&addr.to_le_bytes());
        d[8..12].copy_from_slice(&len.to_le_bytes());
        d[12..14].copy_from_slice(&flags.to_le_bytes());
        d[14..].copy_from_slice(&next.to_le_bytes());
    }

    fn request() -> Vec<u8> {
        let mut ram = vec![0; 4096];
        descriptor(&mut ram, 0, 256, 16, 1, 1);
        descriptor(&mut ram, 1, 512, 512, 1, 2);
        descriptor(&mut ram, 2, 272, 1, 2, 0);
        ram[256] = 1; // write the final sector
        ram[264..272].copy_from_slice(&(DISK_BYTES / 512 - 1).to_le_bytes());
        ram[272] = 0xff;
        ram[512..1024].fill(0x5a);
        ram[130] = 1;
        ram
    }

    #[test]
    fn dirty_ranges_include_split_dma_status_and_used_ring_even_on_short_read() {
        use crate::{abi::PAGE, whp::dirty::Bitmap};
        let mut disk = super::super::scratch();
        let mut ram = request();
        ram.resize(PAGE * 5, 0);
        let mut rings = RINGS;
        rings[4] = (PAGE * 4) as u32;
        descriptor(&mut ram, 1, (PAGE * 2 - 128) as u64, 512, 3, 2);
        descriptor(&mut ram, 2, (PAGE * 3) as u64, 1, 2, 0);
        ram[256] = 0;
        for expected in [IOERR, 0] {
            let mut writes = Writes {
                ram: Bitmap::new(ram.len()),
                disk: Bitmap::new(DISK_BYTES as usize),
            };
            let mut q = Queue::new(8, rings, 0, ram.len()).unwrap();
            q.drain(
                &mut ram,
                &mut disk,
                FEATURES,
                &mut Counts::default(),
                &mut writes,
            )
            .unwrap();
            assert_eq!(ram[PAGE * 3], expected);
            assert_eq!(writes.ram.0, [0b11110]);
            assert_eq!(writes.disk.count(), 0);
            disk.set_len(DISK_BYTES).unwrap();
        }
    }

    #[test]
    fn dirty_disk_blocks_do_not_count_guest_to_disk_data_as_host_ram_writes() {
        use crate::whp::dirty::Bitmap;
        let mut ram = request();
        ram.resize(3 * 4096, 0);
        ram[264..272].copy_from_slice(&7u64.to_le_bytes());
        descriptor(&mut ram, 1, 4096, 1024, 1, 2);
        let mut writes = Writes {
            ram: Bitmap::new(ram.len()),
            disk: Bitmap::new(DISK_BYTES as usize),
        };
        let mut q = Queue::new(8, RINGS, 0, ram.len()).unwrap();
        q.drain(
            &mut ram,
            &mut super::super::scratch(),
            FEATURES,
            &mut Counts::default(),
            &mut writes,
        )
        .unwrap();
        assert_eq!(writes.disk.0[0], 3);
        assert_eq!(writes.ram.0, [1]);
        let mut b = Block {
            queue: Some(q),
            size: 8,
            addresses: RINGS,
            ..Default::default()
        };
        assert!(b.valid(ram.len()));
        b.queue.as_mut().unwrap().used.end += 1;
        assert!(!b.valid(ram.len()));
    }

    #[test]
    fn feature_negotiation_irq_ack_and_reset() {
        let mut disk = super::super::scratch();
        let mut ram = request();
        let mut b = Block::default();
        let mut counts = Counts::default();
        let mut io = |offset, v| {
            b.access(
                offset,
                v,
                (0, &mut ram),
                &mut disk,
                &mut counts,
                &mut Writes::default(),
            )
            .unwrap()
        };
        assert_eq!(io(0x00, None), 0x74726976);
        assert_eq!(io(0x10, None), FEATURES as u32);
        io(0x14, Some(1));
        assert_eq!(io(0x10, None), 1);
        io(0x20, Some(0xffff));
        io(0x70, Some(11));
        assert_eq!(io(0x70, None) & FEATURES_OK, 0);
        io(0x70, Some(0));
        for (offset, value) in [
            (0x70, 3),
            (0x20, FEATURES as u32),
            (0x24, 1),
            (0x20, 1),
            (0x70, 11),
            (0x38, 8),
            (0x90, 128),
            (0xa0, 160),
            (0x44, 1),
            (0x70, 15),
            (0x50, 0),
        ] {
            io(offset, Some(value));
        }
        assert_eq!(io(0x60, None), 1);
        io(0x64, Some(1));
        assert_eq!(io(0x60, None), 0);
        assert_eq!(io(0x44, None), 1);
        io(0x70, Some(0));
        assert_eq!(io(0x44, None), 0);
        assert_eq!(counts.writes, 1);
        assert_eq!((ram[272], word(&ram[168..])), (0, 1));
    }

    #[test]
    fn wrapping_queue_flush_and_scattered_read() {
        let mut disk = super::super::scratch();
        let mut ram = request();
        let mut q = Queue::new(8, RINGS, 0, ram.len()).unwrap();
        let mut counts = Counts::default();
        q.index = u16::MAX;
        ram[130] = 0;
        assert!(
            q.drain(
                &mut ram,
                &mut disk,
                FEATURES,
                &mut counts,
                &mut Writes::default()
            )
            .unwrap()
        );
        assert_eq!((q.index, ram[272], half(&ram[162..])), (0, 0, 0));
        descriptor(&mut ram, 0, 256, 16, 1, 2);
        ram[256..272].fill(0);
        ram[256] = 4;
        ram[130] = 1;
        ram[128] = 1; // suppress the interrupt
        assert!(
            !q.drain(
                &mut ram,
                &mut disk,
                FEATURES,
                &mut counts,
                &mut Writes::default()
            )
            .unwrap()
        );
        assert_eq!(counts.flushes, 1);
        assert_eq!(disk.metadata().unwrap().len(), DISK_BYTES);
        ram = request();
        ram[256] = 0;
        ram[130] = 2;
        ram[512..1024].fill(0);
        descriptor(&mut ram, 1, 512, 128, 3, 3);
        descriptor(&mut ram, 3, 640, 384, 3, 2);
        assert!(
            q.drain(
                &mut ram,
                &mut disk,
                FEATURES,
                &mut counts,
                &mut Writes::default()
            )
            .unwrap()
        );
        assert_eq!((ram[272], word(&ram[176..])), (0, 513));
        assert_eq!(counts.read_bytes, 512);
        assert_eq!(&ram[512..1024], &[0x5a; 512]);
    }

    #[test]
    fn malformed_rings_and_descriptors_cannot_escape_ram() {
        for size in [0, 3, 256, u32::MAX] {
            assert!(Queue::new(size, RINGS, 0, 4096).is_err());
        }
        for (i, v) in [(0, 1), (1, 1), (2, 0), (4, 4096), (5, u32::MAX)] {
            let mut a = RINGS;
            a[i] = v;
            assert!(Queue::new(8, a, 0, 4096).is_err());
        }
        let mut q = Queue::new(8, RINGS, 0, 4096).unwrap();
        for (addr, flags, next) in [
            (u64::MAX, 1, 2),
            (4000, 1, 2),
            (128, 1, 2),
            (512, 5, 2),
            (512, 1, 1),
            (512, 1, 8),
        ] {
            let mut ram = request();
            descriptor(&mut ram, 1, addr, 512, flags, next);
            assert!(q.chain(&ram, 0).is_err());
        }
        let mut ram = request();
        ram[130] = 9;
        assert!(
            q.drain(
                &mut ram,
                &mut super::super::scratch(),
                FEATURES,
                &mut Counts::default(),
                &mut Writes::default()
            )
            .is_err()
        );
    }

    #[test]
    fn nonzero_ram_base_applies_to_rings_and_each_descriptor() {
        let base = 0x8000_0000u64;
        let mut rings = RINGS;
        for i in [0, 2, 4] {
            rings[i] += base as u32;
        }
        let mut ram = request();
        let mut q = Queue::new(8, rings, base, ram.len()).unwrap();
        assert!(Queue::new(8, RINGS, base, ram.len()).is_err());
        assert!(q.chain(&ram, 0).is_err());
        descriptor(&mut ram, 0, base + 256, 16, 1, 1);
        descriptor(&mut ram, 1, base + 512, 9, 3, 3);
        descriptor(&mut ram, 3, base + 700, 11, 3, 2);
        descriptor(&mut ram, 2, base + 272, 1, 2, 0);
        ram[256..272].fill(0);
        ram[256] = 8;
        q.drain(
            &mut ram,
            &mut super::super::scratch(),
            FEATURES,
            &mut Counts::default(),
            &mut Writes::default(),
        )
        .unwrap();
        assert_eq!(ram[272], 0);
        assert_eq!(word(&ram[168..]), 21);
        assert_eq!(
            [&ram[512..521], &ram[700..711]].concat(),
            b"Misa virtio disk\0\0\0\0"
        );
        for bad in [
            base - 1,
            base + ram.len() as u64 - 8,
            base + 512 + (1 << 32),
        ] {
            descriptor(&mut ram, 1, bad, 9, 3, 3);
            assert!(q.chain(&ram, 0).is_err());
        }
    }

    #[test]
    fn invalid_io_returns_status_without_touching_disk() {
        let mut disk = super::super::scratch();
        for (op, sector, code) in [
            (0, 0, IOERR),
            (1, DISK_BYTES / 512, IOERR),
            (1, u64::MAX, IOERR),
            (4, 0, IOERR),
            (99, 0, UNSUPP),
        ] {
            let mut q = Queue::new(8, RINGS, 0, 4096).unwrap();
            let mut ram = request();
            ram[256] = op;
            ram[264..272].copy_from_slice(&sector.to_le_bytes());
            q.drain(
                &mut ram,
                &mut disk,
                FEATURES,
                &mut Counts::default(),
                &mut Writes::default(),
            )
            .unwrap();
            assert_eq!(ram[272], code);
            assert_eq!(disk.metadata().unwrap().len(), 0);
        }
    }
}
