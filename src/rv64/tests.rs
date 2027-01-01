use super::*;
use reference::Reference;
use sv39::{Access::*, WINDOW};

fn fixed_context() -> sv39::Context {
    sv39::Context {
        sys: sv39::System::fixed(),
        ..Default::default()
    }
}

fn walk(ram: &mut [u64], va: u64, access: sv39::Access) -> Result<sv39::Mapping, u32> {
    sv39::walk(ram, &sv39::System::fixed(), va, access)
}

const ELF: &[u8] = include_bytes!("../../tests/fixtures/rv64-checksum.elf");
const ATOMICS: &[u8] = include_bytes!("../../tests/fixtures/rv64-atomics.elf");
const COMPRESSED: &[u8] = include_bytes!("../../tests/fixtures/rv64-atomics-c.elf");
const FLOAT: &[u8] = include_bytes!("../../tests/fixtures/rv64-float.elf");
const FLOAT_RESULT: u64 = 0x4045_2000_0000_0000;
const ATOMIC_RESULT: u64 = 0x0000_0001_8000_002a;
const ENTRY: u64 = 0x1_0001_0000;
const HIGH_HALF: u64 = 0xffff_ffc0_0000_0000;
const CHECKSUM: u64 = 0x7bde_f7bd_ef7b_deef;
const DATA: usize = 64 + 56;

fn amo(op: u32, f: u32, rd: u32, base: u32, src: u32) -> u32 {
    op << 27 | src << 20 | base << 15 | f << 12 | rd << 7 | 0x2f
}

fn leaf(ram: &[u64], va: u64) -> usize {
    let mut table = 0;
    for shift in [30, 21] {
        table = (ram[table + (va as usize >> shift & 511)] >> 10) as usize * 512;
    }
    table + (va as usize >> 12 & 511)
}

#[test]
fn atomic_image_and_interpreter() {
    for (bytes, rvc) in [(ATOMICS, false), (COMPRESSED, true)] {
        check_atomics(bytes, rvc);
    }
}

fn check_atomics(bytes: &[u8], rvc: bool) {
    let image = Image::load(bytes).unwrap();
    assert_eq!(image.rvc, rvc);
    assert_eq!(image.entry, ENTRY);
    let mut r = Reference::new(&image);
    let mut operations = BTreeSet::new();
    let mut fences = 0;
    let mut saw_short = false;
    for _ in 0..128 {
        let stop = r.step().err();
        let w = r.word.unwrap();
        saw_short |= w & 3 != 3;
        if w & 127 == 0x2f {
            operations.insert((w >> 27, w >> 12 & 7));
        } else if w == 0x100f {
            fences += 1;
        }
        if let Some(stop) = stop {
            assert_eq!(stop, Stop::Result(ATOMIC_RESULT));
            // AMOADD.W, LR.D and SC.D must actually execute.
            assert_eq!(operations, BTreeSet::from([(0, 2), (2, 3), (3, 3)]));
            assert_eq!(fences, 1);
            assert_eq!(saw_short, rvc);
            return;
        }
    }
    panic!("atomic fixture failed to terminate");
}

#[test]
fn atomic_permissions_and_dirty_bits() {
    let mut b = Builder::default();
    b.segment(HIGH_HALF, 8, R | W, &[42]).unwrap();
    b.segment(ENTRY, 8, R, &[]).unwrap();
    let mut ram = b.finish(ENTRY, false).ram;
    let mut c = fixed_context();
    let slot = leaf(&ram, HIGH_HALF);
    let at = (ram[slot] >> 10) as usize * 512;
    c.x[3] = HIGH_HALF;
    c.x[4] = u64::MAX;
    let lr = amo(2, 3, 0, 3, 0);
    let sc = amo(3, 3, 5, 3, 4);
    atomic::execute(&mut c, &mut ram, lr).unwrap();
    assert_ne!(c.reservation, 0);
    assert_eq!(ram[slot] & 0xc0, 0x40);
    // A mismatched SC.W dirties the translation and consumes LR.D.
    atomic::execute(&mut c, &mut ram, amo(3, 2, 5, 3, 4)).unwrap();
    assert_eq!((c.x[5], c.reservation, ram[at]), (1, 0, 42));
    assert_eq!(ram[slot] & 0xc0, 0xc0);
    atomic::execute(&mut c, &mut ram, sc).unwrap();
    assert_eq!((c.x[5], ram[at]), (1, 42));
    c.x[3] = ENTRY;
    let ro = leaf(&ram, ENTRY);
    for word in [sc, amo(0, 2, 5, 3, 4)] {
        assert_eq!(atomic::execute(&mut c, &mut ram, word), Err((15, ENTRY)));
        assert_eq!(ram[ro] & 0xc0, 0);
        assert_eq!(c.x[5], 1);
    }

    // A valid leaf pointing past RAM raises an access fault before A/D updates.
    ram[ro] = V | R | W | (1 << 40);
    for (word, cause) in [(lr, 5), (sc, 7), (amo(1, 2, 5, 3, 4), 7)] {
        assert_eq!(atomic::execute(&mut c, &mut ram, word), Err((cause, ENTRY)));
        assert_eq!(ram[ro] & 0xc0, 0);
        assert_eq!(c.x[5], 1);
    }
}

#[test]
fn amo_results_with_signed_and_unsigned_operands() {
    let mut b = Builder::default();
    b.segment(0, 8, R | W, &[]).unwrap();
    let mut ram = b.finish(0, false).ram;
    let at = walk(&mut ram, 0, Load).unwrap().pa / 8;
    let mut c = fixed_context();
    // In either width, the old value has its sign bit set and the
    // source is positive. Give the two operands one common low bit.
    for (f, sign) in [(2, 1u64 << 31), (3, 1 << 63)] {
        let a = sign | 3;
        c.x[4] = 5;
        for (op, expected) in [
            (0, sign | 8),
            (1, 5),
            (4, sign | 6),
            (8, sign | 7),
            (12, 1),
            (16, a),
            (20, 5),
            (24, 5),
            (28, a),
        ] {
            for order in 0..4 {
                ram[at] = a;
                let word = amo(op, f, 5, 0, 4) | order << 25;
                atomic::execute(&mut c, &mut ram, word).unwrap();
                assert_eq!(ram[at], expected, "word {word:#x}");
                assert_eq!(c.x[5], if f == 2 { a as i32 as u64 } else { a });
            }
        }
    }
}

#[test]
fn checksum_image_and_interpreter() {
    assert_eq!(elf::architecture(ELF), Ok(elf::Arch::Rv64));
    let image = Image::load(ELF).unwrap();
    assert_eq!(image.entry, ENTRY);
    let mut oracle = Reference::new(&image);
    let mut visited = BTreeSet::new();
    for _ in 0..10_000 {
        visited.insert(oracle.pc >> 12);
        if let Err(stop) = oracle.step() {
            assert_eq!(stop, Stop::Result(CHECKSUM));
            assert_eq!(visited, BTreeSet::from([ENTRY >> 12, (ENTRY >> 12) + 1]));
            // _start exits from inside its own stack frame.
            assert!((SP - STACK..SP).contains(&oracle.x[2]));
            assert_eq!(oracle.x[2] & 15, 0);
            let at = walk(&mut oracle.ram, ENTRY + 0x2100, Load).unwrap().pa;
            assert_eq!(oracle.ram[at / 8], CHECKSUM);
            return;
        }
    }
    panic!("checksum failed to terminate");
}

#[test]
fn reject_malformed_elf64_before_install() {
    for len in [0, 4, 63, 64, 128, 0x3000] {
        assert!(Image::load(&ELF[..len]).is_err());
    }
    for (at, bytes) in [
        (4, vec![1]),
        (5, vec![2]),
        (16, vec![3]),
        (18, vec![40]),
        (20, vec![2]),
        (48, vec![6]),
        (48, vec![7]),
        (52, vec![0]),
        (54, vec![0]),
        (DATA, vec![2]),
        (DATA, vec![3]),
        (DATA, vec![7]),
        (DATA + 4, vec![7]),
        (DATA + 4, vec![2]),
        (64 + 4, vec![4]),
    ] {
        let mut bad = ELF.to_vec();
        bad[at..at + bytes.len()].copy_from_slice(&bytes);
        assert!(Image::load(&bad).is_err(), "offset {at}");
    }
    for (at, value) in [
        (24, ENTRY + 2),
        (24, ENTRY + 0x2000),
        (24, ENTRY + 0x1030),
        (32, u64::MAX),
        (DATA + 8, u64::MAX),
        (DATA + 16, ENTRY),
        (DATA + 16, ENTRY + 0x2001),
        (DATA + 16, 1 << 38),
        (DATA + 16, HIGH_HALF - PAGE as u64),
        (DATA + 16, SP - 8 * 4096),
        (DATA + 16, GUARD),
        (DATA + 32, 0x109),
        (DATA + 40, RAM_SIZE as u64),
        (DATA + 48, 3),
    ] {
        let mut bad = ELF.to_vec();
        bad[at..at + 8].copy_from_slice(&value.to_le_bytes());
        assert!(Image::load(&bad).is_err(), "offset {at}, {value:#x}");
    }
    let mut b = Builder::default();
    assert!(b.segment(u64::MAX, 2, R, &[]).is_err());
    assert!(b.segment((1 << 38) - 1, 2, R, &[]).is_err());
    assert!(b.segment(0, (RAM_SIZE - PAGE) as u64, R, &[]).is_err());
}

#[test]
fn rvc_entry_must_be_aligned_and_fully_file_backed() {
    let mut bytes = ELF.to_vec();
    let entry = ENTRY + 0x102a; // last halfword of the executable segment
    bytes[24..32].copy_from_slice(&entry.to_le_bytes());
    bytes[0x202a..0x202c].copy_from_slice(&0x9002u16.to_le_bytes());
    assert!(Image::load(&bytes).is_err());
    bytes[48] = 1;
    let image = Image::load(&bytes).unwrap();
    assert_eq!(Reference::new(&image).step(), Err(Stop::Trap(3, entry)));
    bytes[24..32].copy_from_slice(&(ENTRY + 1).to_le_bytes());
    assert!(Image::load(&bytes).is_err());
    bytes[24..32].copy_from_slice(&entry.to_le_bytes());
    bytes[0x202a] = 0x13;
    bytes[64 + 40] = 0x30; // zero-fill cannot supply the missing half
    assert!(Image::load(&bytes).is_err());
    for flags in [7, 8, 17, 32, 0x8000_0001u32] {
        let mut bad = COMPRESSED.to_vec();
        bad[48..52].copy_from_slice(&flags.to_le_bytes());
        assert!(elf::architecture(&bad).is_err());
    }
}

#[test]
fn rvc_entry_spans_distinct_executable_segments() {
    let mut bytes = ELF.to_vec();
    let entry = ENTRY + 4094;
    bytes[48] = 1;
    bytes[24..32].copy_from_slice(&entry.to_le_bytes());
    for offset in [64 + 32, 64 + 40] {
        bytes[offset..offset + 8].copy_from_slice(&4096u64.to_le_bytes());
    }
    bytes[DATA + 16..DATA + 24].copy_from_slice(&(ENTRY + 4096).to_le_bytes());
    bytes[0x1ffe..0x2000].copy_from_slice(&0x0073u16.to_le_bytes());
    bytes[0x3000..0x3002].copy_from_slice(&0x0010u16.to_le_bytes());
    assert!(Image::load(&bytes).is_err()); // second segment lacks X
    bytes[DATA + 4] = 1;
    bytes[64..DATA + 56].rotate_left(56);
    let image = Image::load(&bytes).unwrap();
    assert_eq!(Reference::new(&image).step(), Err(Stop::Trap(3, entry)));
}

#[test]
fn fixed_permissions_ad_bits_and_canonical_boundaries() {
    let mut ram = Image::load(ELF).unwrap().ram;
    assert_eq!(walk(&mut ram, ENTRY, Store), Err(15));
    assert_eq!(walk(&mut ram, GUARD, Load), Err(13));
    assert_eq!(walk(&mut ram, SP, Store), Err(15));
    assert_eq!(walk(&mut ram, SP - 4, Fetch), Err(12));
    let data = ENTRY + 0x2000;
    assert_eq!(walk(&mut ram, data, Fetch), Err(12));
    let clean = walk(&mut ram, data, Load).unwrap();
    assert!(!clean.writable);
    assert_eq!(ram[clean.pa / 8], 0x0706_0504_0302_0100);
    assert_eq!(ram[clean.pa / 8 + 32], 0);
    let dirty = walk(&mut ram, data, Store).unwrap();
    assert_eq!(dirty.pa, clean.pa);
    assert!(dirty.writable);
    assert!(walk(&mut ram, data, Load).unwrap().writable);
    for invalid in [1 << 38, HIGH_HALF - 1, ENTRY + WINDOW] {
        assert_eq!(walk(&mut ram, invalid, Fetch), Err(12));
    }
    let mut b = Builder::default();
    b.segment((1 << 38) - 1, 1, R, &[1]).unwrap();
    b.segment(HIGH_HALF, 1, X, &[2]).unwrap();
    b.segment(u64::MAX, 1, R, &[3]).unwrap();
    let mut ram = b.finish(HIGH_HALF, false).ram;
    for (addr, access, value) in [
        ((1 << 38) - 1, Load, 1),
        (HIGH_HALF, Fetch, 2),
        (u64::MAX, Load, 3),
    ] {
        let pa = walk(&mut ram, addr, access).unwrap().pa;
        assert_eq!(object::pod::bytes_of_slice(&ram)[pa], value);
    }
    assert_eq!(walk(&mut ram, HIGH_HALF, Load), Err(13));
}

#[test]
fn malformed_tables_and_out_of_range_ppns_never_set_ad() {
    let mut b = Builder::default();
    b.segment(0, 4, R | W, &[]).unwrap();
    let good = b.finish(0, false).ram;
    let mid = (good[0] >> 10) as usize * 512;
    let leaf = (good[mid] >> 10) as usize * 512;
    for (slot, bits, cause) in [
        (0, 0, 15),
        (0, V | 64, 15),
        (mid, V | 128, 15),
        (mid, V | R, 15),
        (leaf, V, 15),
        (leaf, V | W, 15),
        (leaf, good[leaf] | 16, 15),
        (leaf, good[leaf] | 1 << 63, 15),
        (leaf, good[leaf] | 1 << 54, 15),
        (0, V | 1 << 53, 7),
        (mid, V | 1 << 30, 7),
        (leaf, V | R | W | 1 << 30, 7),
    ] {
        let mut ram = good.clone();
        ram[slot] = bits;
        assert_eq!(walk(&mut ram, 0, Store), Err(cause));
        assert_eq!(ram[slot], bits);
    }
}

#[test]
fn sparse_pool_reuses_tables_and_bounds_exhaustion() {
    let mut pool = vec![0; 4 * 512];
    let mut ctx = sv39::Context {
        shadow_pages: 1,
        ..Default::default()
    };
    let hit = || sv39::Mapping {
        pa: PAGE,
        writable: false,
        leaf_shift: 12,
    };
    assert!(sv39::shadow(&mut pool, &mut ctx, WINDOW, hit()));
    assert_eq!(ctx.shadow_pages, 3);
    assert_eq!(pool[1024], (1 << 63) | (RAM + PAGE) as u64 | 1);
    pool[0] |= 32;
    assert!(sv39::shadow(&mut pool, &mut ctx, WINDOW + 4096, hit()));
    assert_eq!(ctx.shadow_pages, 3);
    assert!(sv39::shadow(&mut pool, &mut ctx, WINDOW + (1 << 21), hit()));
    assert_eq!(ctx.shadow_pages, 4);
    assert!(!sv39::shadow(
        &mut pool,
        &mut ctx,
        WINDOW + (1 << 30),
        hit()
    ));
    assert_eq!(pool[1], 0);
    assert_eq!(ctx.shadow_pages, 4);
}

mod board;
mod float;
mod supervisor;
#[cfg(misa_host)]
mod whp;
