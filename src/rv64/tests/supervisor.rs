use super::*;
use sv39::{MODE, System, U};

pub(super) const ELF_S: &[u8] = include_bytes!("../../../tests/fixtures/rv64-supervisor.elf");

#[test]
fn csr_side_effects_depend_on_write_intent() {
    use crate::guest::Effect;
    use crate::rv64::supervisor::{execute, trap};

    let mut ctx = sv39::Context {
        reservation: 3,
        ..Default::default()
    };
    ctx.sys.satp = MODE | 1;
    ctx.x[1] = (9 << 60) | 42;
    // Unsupported MODE, a register read and an immediate read all preserve LR.
    for word in [0x1800_9173, 0x1800_2173, 0x1800_7173] {
        assert_eq!(execute(&mut ctx, word), Ok(Effect::None));
        assert_eq!(
            (ctx.x[2], ctx.sys.satp, ctx.reservation),
            (MODE | 1, MODE | 1, 3)
        );
    }
    // CSRRS with x3 containing zero still writes the same value back.
    assert_eq!(execute(&mut ctx, 0x1801_a073), Ok(Effect::All));
    assert_eq!(ctx.reservation, 0);
    ctx.x[1] = u64::from(SUM | SIE);
    assert_eq!(execute(&mut ctx, 0x1000_9073), Ok(Effect::Data));
    assert_eq!(execute(&mut ctx, 0x1000_9073), Ok(Effect::None));
    assert_eq!(execute(&mut ctx, 0x1050_1073), Ok(Effect::None));
    ctx.exec.key = HIGH_HALF;
    ctx.exec.fault_kind = 9;
    assert_eq!(trap(&mut ctx), Effect::None);
    assert_eq!(
        (ctx.sys.sepc, ctx.exec.key, ctx.sys.sstatus),
        (HIGH_HALF, 0, u64::from(SUM | SPIE | SPP))
    );
    assert_eq!(execute(&mut ctx, 0x1020_0073), Ok(Effect::None));
    assert_eq!(
        (ctx.exec.key, ctx.sys.sstatus),
        (HIGH_HALF, u64::from(SUM | SIE | SPIE))
    );
}

#[test]
fn supervisor_image_and_interpreter() {
    let image = Image::load_supervisor(ELF_S).unwrap();
    assert!(image.rvc);
    assert_eq!(image.entry, 0x10000);
    let mut r = Reference::new(&image);
    assert_eq!(r.x, [0; 32]);
    assert_eq!(r.sys, System::default());
    let mut traps = Vec::new();
    let mut users = BTreeSet::new();
    for _ in 0..512 {
        let user = r.sys.user != 0;
        if user {
            users.insert(r.sys.satp);
        }
        if let Err(stop) = r.step() {
            assert_eq!(stop, Stop::Result(43));
            assert_eq!(traps, [8, 13, 8]);
            assert_eq!(users.len(), 2);
            assert_eq!(r.sys.sstatus & 0x6000, 0x6000);
            assert_eq!(r.x[18], 42);
            return;
        }
        if user && r.sys.user == 0 {
            assert!(r.pc >= HIGH_HALF);
            traps.push(r.sys.scause);
            if r.sys.scause == 13 {
                assert_eq!((r.sys.sepc, r.sys.stval), (0x1_4000_0002, 0x1_4000_1000));
            }
        }
    }
    panic!("supervisor failed to terminate");
}

#[test]
fn supervisor_physical_segments_and_entry() {
    let change = |offset: usize, n: u64| {
        let mut bytes = ELF_S.to_vec();
        bytes[offset..offset + 8].copy_from_slice(&n.to_le_bytes());
        bytes
    };
    assert!(Image::load_supervisor(ELF).is_err());
    for (offset, value) in [
        (24, 0x10001),
        (24, 0x13000),
        (64 + 24, 0x1000_0001_0000),
        (DATA + 40, RAM_SIZE as u64),
        (DATA + 40, u64::MAX),
    ] {
        assert!(Image::load_supervisor(&change(offset, value)).is_err());
    }
    let mut bytes = change(64 + 32, 2);
    bytes[4096..4098].copy_from_slice(&0x0013u16.to_le_bytes());
    assert!(Image::load_supervisor(&bytes).is_err()); // missing second half
    bytes[4096..4098].copy_from_slice(&0x0001u16.to_le_bytes());
    bytes[64 + 4] = 7;
    let mut put = |offset, n: u64| bytes[offset..offset + 8].copy_from_slice(&n.to_le_bytes());
    put(64 + 40, 2);
    put(DATA + 16, 0x10002);
    put(DATA + 24, 0x10002);
    put(DATA + 48, 1);
    let image = Image::load_supervisor(&bytes).unwrap();
    assert_eq!(image.ram[0x10000 / 8], 1);
    bytes[64 + 40] = 3;
    assert!(Image::load_supervisor(&bytes).is_err()); // BSS overlap
}

#[test]
fn bare_and_sv39_leaf_sizes_permissions_and_bounds() {
    let mut ram = vec![0u64; RAM_SIZE / 8];
    let mut s = System::default();
    for (access, cause) in [(Fetch, 1), (Load, 5), (Store, 7)] {
        assert_eq!(sv39::walk(&mut ram, &s, 0, access).unwrap().pa, 0);
        for va in [RAM_SIZE as u64, WINDOW, HIGH_HALF] {
            assert_eq!(sv39::walk(&mut ram, &s, va, access), Err(cause));
        }
    }
    s.satp = MODE | 1;
    for level in 0..3 {
        ram[512] = V | (2 << 10);
        ram[1024] = V | (3 << 10);
        let slot = (3 - level) * 512;
        let pa = [0x380000, 0x200000, 0][level];
        let base = V | R | W | X | (pa >> 2);
        ram[slot] = base;
        let offset = [4095, 0x1fffff, 0x3fffff][level];
        let hit = sv39::walk(&mut ram, &s, offset, Load).unwrap();
        assert_eq!(hit.leaf_shift, [12, 21, 30][level]);
        assert_eq!(hit.pa as u64, pa + offset);
        assert!(!hit.writable);
        assert_eq!(ram[slot], base | 64);
        assert!(sv39::walk(&mut ram, &s, offset, Store).unwrap().writable);
        assert_eq!(ram[slot], base | 192);
        let mut invalid = vec![base | 1 << 54, V | W, V | U, V | 64, V | 128];
        if level > 0 {
            invalid.push(base | (1 << 10)); // misaligned superpage
        }
        for bits in invalid {
            ram[slot] = bits;
            assert_eq!(sv39::walk(&mut ram, &s, 0, Fetch), Err(12));
            assert_eq!(ram[slot], bits);
        }
        ram[slot] = base | 1 << 53;
        assert_eq!(sv39::walk(&mut ram, &s, 0, Store), Err(7));
        assert_eq!(ram[slot], base | 1 << 53);
    }
    ram[512] = V | X | U;
    s.sstatus = u64::from(SUM | MXR);
    assert_eq!(sv39::walk(&mut ram, &s, 0, Fetch), Err(12));
    assert_eq!(sv39::walk(&mut ram, &s, RAM_SIZE as u64, Load), Err(5));
    assert_eq!(ram[512], V | X | U);
    assert!(sv39::walk(&mut ram, &s, 0, Load).is_ok());
    s.user = 1;
    assert!(sv39::walk(&mut ram, &s, 0, Fetch).is_ok());
    s.satp |= 1 << 43;
    assert_eq!(sv39::walk(&mut ram, &s, 0, Fetch), Err(1));
}

#[test]
fn shadow_superpages_are_bounded_and_never_followed_as_tables() {
    let mut pool = vec![0; 8 * 512];
    let mut c = sv39::Context {
        shadow_pages: 1,
        large_pages: 1,
        ..Default::default()
    };
    let hit = |leaf_shift, writable| sv39::Mapping {
        pa: RAM_SIZE - PAGE,
        writable,
        leaf_shift,
    };
    let va = WINDOW + SHADOW_SPAN as u64 - PAGE as u64;
    assert!(sv39::shadow(&mut pool, &mut c, va, hit(30, false)));
    assert_eq!(pool[512], (1 << 63) | (RAM + SHADOW_SPAN) as u64 | 0x81);
    pool[512] |= 32; // accessed by hardware
    assert!(sv39::shadow(&mut pool, &mut c, va, hit(30, true)));
    let leaf = (1 << 63) | (RAM + SHADOW_SPAN) as u64 | 0x83;
    assert_eq!(pool[512], leaf);
    assert_eq!(c.paging.large, 1);
    assert_eq!(c.shadow_pages, 2);
    assert!(!sv39::shadow(&mut pool, &mut c, va, hit(12, true)));
    assert_eq!(pool[512], leaf);
    for (n, shift) in [0, 12].into_iter().enumerate() {
        let at = va + ((n + 1) * SHADOW_SPAN) as u64;
        assert!(sv39::shadow(&mut pool, &mut c, at, hit(shift, false)));
        assert_eq!(pool[513 + n] & 0x80, 0);
    }
    assert_eq!(c.shadow_pages, 4);
    assert_eq!(c.paging.large, 1);
}
