use super::*;
use reference::Reference;
use sv39::{Access::*, WINDOW, walk};

const ELF: &[u8] = include_bytes!("../../tests/fixtures/rv64-checksum.elf");
const ENTRY: u64 = 0x1_0001_0000;
const HIGH_HALF: u64 = 0xffff_ffc0_0000_0000;
const CHECKSUM: u64 = 0x7bde_f7bd_ef7b_deef;
const DATA: usize = 64 + 56;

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
        (48, vec![1]),
        (48, vec![4]),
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
    let mut ram = b.finish(HIGH_HALF).ram;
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
    let good = b.finish(0).ram;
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
    let mut used = 1;
    let hit = || sv39::Mapping {
        pa: PAGE,
        writable: false,
    };
    assert!(sv39::shadow(&mut pool, &mut used, WINDOW, hit()));
    assert_eq!(used, 3);
    assert_eq!(pool[1024], (1 << 63) | (RAM + PAGE) as u64 | 1);
    pool[0] |= 32;
    assert!(sv39::shadow(&mut pool, &mut used, WINDOW + 4096, hit()));
    assert_eq!(used, 3);
    assert!(sv39::shadow(
        &mut pool,
        &mut used,
        WINDOW + (1 << 21),
        hit()
    ));
    assert_eq!(used, 4);
    assert!(!sv39::shadow(
        &mut pool,
        &mut used,
        WINDOW + (1 << 30),
        hit()
    ));
    assert_eq!(pool[1], 0);
    assert_eq!(used, 4);
}

#[cfg(misa_host)]
mod whp;
