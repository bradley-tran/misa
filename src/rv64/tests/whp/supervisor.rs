use super::*;
use crate::rv64::tests::supervisor::ELF_S;
use sv39::{MODE, U};

const PC: u64 = 0x1000;
const ROOT: u64 = 0x2000;
const TABLE: u64 = 0x4000;
const VA: u64 = 0x1_4000_0000;
const SATP: u64 = MODE | (ROOT >> 12);
const RWX: u64 = V | R | W | X;
const ECALL: u32 = 0x73;
const SRET: u32 = 0x1020_0073;
const SFENCE: u32 = 0x1200_0073;
const RESULT_REG: (usize, u64) = (17, RESULT_CALL as u64);

fn csr(addr: u32, op: u32, rd: u32, rs: u32) -> u32 {
    addr << 20 | rs << 15 | op << 12 | rd << 7 | 0x73
}

fn write(addr: u32, rs: u32) -> u32 {
    csr(addr, 1, 0, rs)
}

fn read(addr: u32, rd: u32) -> u32 {
    csr(addr, 2, rd, 0)
}

fn put(image: &mut Image, at: u64, words: &[u32]) {
    let bytes = object::pod::bytes_of_slice(words);
    let start = at as usize;
    object::pod::bytes_of_slice_mut(&mut image.ram)[start..start + bytes.len()]
        .copy_from_slice(bytes);
}

fn bare(words: &[u32]) -> Image {
    let mut image = Image {
        entry: PC,
        rvc: false,
        supervisor: true,
        ram: vec![0; RAM_SIZE / 8],
    };
    put(&mut image, PC, words);
    image
}

// Low supervisor identity gigapage plus a third-level table at VA.
fn paged(words: &[u32], leaves: &[u64]) -> Image {
    let mut image = bare(words);
    image.ram[ROOT as usize / 8] = RWX;
    image.ram[ROOT as usize / 8 + 5] = 0xc01;
    image.ram[0x3000 / 8] = (TABLE >> 2) | V;
    image.ram[TABLE as usize / 8..][..leaves.len()].copy_from_slice(leaves);
    image
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn compiled_supervisor() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    check(&Image::load_supervisor(ELF_S).unwrap(), &[], Done(43));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn csr_forms_warl_masks_and_zero_vector() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let words = [
        csr(0x140, 1, 3, 3),
        csr(0x140, 2, 4, 6),
        csr(0x140, 3, 5, 6),
        csr(0x140, 5, 7, 3),
        csr(0x140, 6, 8, 12),
        csr(0x140, 7, 9, 5),
        read(0x140, 10),
        write(0x141, 11),
        read(0x141, 12),
        write(0x100, 11),
        read(0x100, 13),
        write(0x142, 11),
        write(0x143, 11),
        write(0x180, 14),
        read(0x180, 15),
        write(0x180, 11),
        read(0x180, 16),
        write(0x180, 6),
        ECALL,
    ];
    for rvc in [false, true] {
        let mut p = paged(&words, &[]);
        p.rvc = rvc;
        let r = check(
            &p,
            &[
                RESULT_REG,
                (3, WINDOW),
                (6, 8),
                (11, u64::MAX),
                (14, SATP | (0xffff << 44)),
            ],
            Done(10),
        );
        assert_eq!(&r.x[3..=9], &[0, WINDOW, WINDOW + 8, 8, WINDOW, 3, 15]);
        assert_eq!(r.x[12], if rvc { !1 } else { !3 });
        assert_eq!(r.x[13], 0x8000_0002_000c_6122);
        assert_eq!(&r.x[15..=16], &[SATP, SATP]);
        assert_eq!((r.sys.scause, r.sys.stval, r.sys.satp), (!0, !0, 0));
    }
    // A read leaves stvec uninstalled. A set with a nonzero rs1 encoding
    // containing zero installs the handler, even though its address is zero.
    check(&bare(&[read(0x105, 4), END]), &[], Trap(3, PC + 4));
    let mut p = bare(&[csr(0x105, 2, 4, 3), END]);
    put(&mut p, 0, &[read(0x142, 10), ECALL]);
    let r = check(&p, &[RESULT_REG], Done(3));
    assert_eq!((r.sys.sepc, r.sys.stval), (PC + 4, PC + 4));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn user_privileged_instructions_and_nested_traps() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    for word in [SRET, SFENCE, read(0x100, 6), write(0x180, 6), ECALL] {
        let mut p = bare(&[
            write(0x105, 0),
            write(0x141, 3),
            write(0x100, 4),
            SRET,
            word,
        ]);
        put(
            &mut p,
            0,
            &[
                read(0x100, 6),
                read(0x142, 10),
                read(0x143, 7),
                write(0x105, 5),
                END,
            ],
        );
        put(&mut p, 0x40, &[ECALL]);
        let r = check(
            &p,
            &[RESULT_REG, (3, PC + 16), (4, 32), (5, 0x43)],
            Done(if word == ECALL { 8 } else { 2 }),
        );
        assert_eq!(r.x[6], 0x2_0000_0020);
        assert_eq!(r.x[7], if word == ECALL { 0 } else { word.into() });
        assert_eq!(
            (r.sys.sstatus, r.sys.sepc, r.sys.scause, r.sys.stval),
            (256, 16, 3, 16)
        );
    }
    for word in [
        0x1050_0073,
        0x3020_0073,
        read(0x300, 3),
        csr(0x180, 4, 1, 1),
    ] {
        check(&bare(&[word]), &[], Trap(2, word.into()));
    }
    check(
        &bare(&[ECALL]),
        &[(17, RESULT_REG.1 | (1 << 32))],
        Trap(9, 0),
    );
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn split_fetch_repair_and_inaccessible_vector_budget() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    // A split ADDI starts on the last halfword of a page above 4 GiB.
    // Its suffix is at PA 0, initially unmapped. No host exit for the fault.
    let mut p = paged(
        &[write(0x105, 5), write(0x180, 3), i(0x67, 0, 0, 4, 0)],
        &[0x140b],
    );
    p.rvc = true;
    put(&mut p, 0x5ffe, &[0x0513]);
    put(&mut p, 0, &[0x0073_02a0, 0]);
    put(&mut p, 0x800, &[store(3, 6, 7), SFENCE, SRET]);
    let r = check(
        &p,
        &[
            RESULT_REG,
            (3, SATP),
            (4, VA + 4094),
            (5, 0x800),
            (6, TABLE + 8),
            (7, V | X),
        ],
        Done(42),
    );
    assert_eq!(
        (r.sys.sepc, r.sys.scause, r.sys.stval),
        (VA + 4094, 12, VA + 4096)
    );
    assert_eq!(r.sys.sstatus, 32);
    let p = bare(&[write(0x105, 3), END]);
    for backend in Backend::ALL {
        let mut m = Machine::new(&p, backend).unwrap();
        m.ctx().x[3] = WINDOW;
        m.ctx().exec.left = 9;
        assert_eq!(m.execute(BLOCK_WORDS).unwrap(), Stop::Budget);
        assert_eq!((m.translations, m.returns), (2, 3));
        let c = m.ctx();
        assert_eq!(
            (c.exec.left, c.sys.sepc, c.sys.scause, c.sys.stval),
            (0, WINDOW, 1, WINDOW)
        );
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn satp_switch_replaces_warm_code_and_data() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let call = i(0x67, 0, 1, 4, 0);
    let ret = i(0x67, 0, 0, 1, 0);
    let ld = i(3, 3, 10, 5, 0);
    let mut p = paged(
        &[write(0x180, 3), call, write(0x180, 6), call, ECALL],
        &[0x140b, 0x1803],
    );
    put(&mut p, 0x5000, &[ld, i(0x13, 0, 11, 10, 1), ret]);
    put(&mut p, 0x7000, &[ld, i(0x13, 0, 10, 10, 2), ret]);
    p.ram[0x6000 / 8] = 10;
    p.ram[0x8000 / 8] = 40;
    p.ram[0x9000 / 8] = RWX;
    p.ram[0x9000 / 8 + 5] = 0x2801;
    p.ram[0xa000 / 8] = 0x2c01;
    p.ram[0xb000 / 8] = 0x1c0b;
    p.ram[0xb000 / 8 + 1] = 0x2003;
    let r = check(
        &p,
        &[
            RESULT_REG,
            (3, SATP),
            (4, VA),
            (5, VA + 4096),
            (6, MODE | 9),
        ],
        Done(42),
    );
    assert_eq!(r.x[11], 11);
    // The very next instruction changes physical frames on enabling Sv39.
    let mut p = bare(&[write(0x180, 3), END]);
    p.ram[0x2000 / 8] = 0xc01;
    p.ram[0x3000 / 8] = 0x80000 | RWX; // identity offset into second 2 MiB
    put(&mut p, 0x201004, &[i(0x13, 0, 10, 0, 42), ECALL]);
    check(&p, &[RESULT_REG, (3, SATP)], Done(42));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn sfence_remaps_then_revokes_execute_permission() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let call = i(0x67, 0, 1, 4, 0);
    let ret = i(0x67, 0, 0, 1, 0);
    let mut p = paged(
        &[
            write(0x180, 3),
            call,
            store(3, 5, 6),
            SFENCE | 4 << 15 | 7 << 20,
            call,
            store(3, 5, 7),
            SFENCE,
            call,
            END,
        ],
        &[0x140b],
    );
    put(&mut p, 0x5000, &[i(0x13, 0, 10, 10, 1), ret]);
    put(&mut p, 0x6000, &[i(0x13, 0, 10, 10, 2), ret]);
    let r = check(
        &p,
        &[(3, SATP), (4, VA), (5, TABLE), (6, 0x180b), (7, 0x1803)],
        Trap(12, VA),
    );
    assert_eq!(r.x[10], 3);
    assert_eq!(r.ram[TABLE as usize / 8], 0x1803);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn permission_changes_revoke_cached_mappings() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let ld = i(3, 3, 10, 4, 0);
    for (status, flags) in [(SUM, U | R), (MXR, X)] {
        let mut p = paged(
            &[
                write(0x180, 3),
                write(0x100, 5),
                ld,
                write(0x100, 0),
                i(3, 3, 11, 4, 0),
                END,
            ],
            &[0x1401 | flags],
        );
        p.ram[0x5000 / 8] = 42;
        let r = check(&p, &[(3, SATP), (4, VA), (5, status.into())], Trap(13, VA));
        assert_eq!((r.x[10], r.x[11]), (42, 0));
    }
    // Reusing a warm supervisor entry after SRET would skip the U check.
    let mut p = paged(
        &[
            write(0x105, 0),
            write(0x180, 3),
            i(0x67, 0, 1, 4, 0),
            write(0x141, 4),
            SRET,
        ],
        &[0x140b],
    );
    put(
        &mut p,
        0x5000,
        &[i(0x13, 0, 10, 10, 1), i(0x67, 0, 0, 1, 0)],
    );
    put(&mut p, 0, &[ECALL]);
    let r = check(&p, &[RESULT_REG, (3, SATP), (4, VA)], Done(1));
    assert_eq!((r.sys.scause, r.sys.sepc), (12, VA));
    // A handler with SUM clear must fault on an address just read by U.
    let mut p = paged(
        &[write(0x105, 0), write(0x180, 3), write(0x141, 5), SRET],
        &[0x1413, 0x181b],
    );
    put(&mut p, 0x6000, &[ld, ECALL]);
    put(&mut p, 0, &[write(0x105, 6), i(3, 3, 11, 4, 0), END]);
    put(&mut p, 0x800, &[ECALL]);
    p.ram[0x5000 / 8] = 42;
    let r = check(
        &p,
        &[RESULT_REG, (3, SATP), (4, VA), (5, VA + 4096), (6, 0x800)],
        Done(42),
    );
    assert_eq!((r.x[11], r.sys.scause, r.sys.stval), (0, 13, VA));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn fs_off_checks_cached_transfers_helpers_and_compressed_words() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let call = i(0x67, 0, 1, 4, 0);
    let ret = i(0x67, 0, 0, 1, 0);
    for word in [
        i(7, 3, 0, 3, 0),
        store(3, 3, 1) | 4,
        read(3, 10),
        0x0200_0053,
    ] {
        let mut p = bare(&[write(0x100, 5), call, write(0x100, 0), call, ECALL]);
        put(&mut p, 0x800, &[word, ret]);
        let r = check(
            &p,
            &[(3, 0x6000), (4, 0x800), (5, 0x2000)],
            Trap(2, word.into()),
        );
        assert_eq!((r.sys.sepc, r.sys.sstatus), (0x800, 0));
    }
    // Disabled FP must win over a misaligned access and report the raw halfword.
    for h in [0x2000, 0xa000, 0x2782, 0xa002] {
        let mut p = bare(&[h]);
        p.rvc = true;
        check(&p, &[(2, 1), (8, 1)], Trap(2, h.into()));
    }
    let fld = i(7, 3, 1, 3, 0);
    let r = check(
        &bare(&[write(0x100, 5), fld]),
        &[(3, WINDOW), (5, 0x4000)],
        Trap(5, WINDOW),
    );
    assert_eq!(r.sys.sstatus, 0x4000);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn fs_tracks_committed_writes_and_only_new_flags() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let flt = 0xa200_1053; // FLT.D x0,f0,f0 raises NV for quiet NaN
    let mut p = bare(&[
        write(0x100, 3),
        read(0x100, 6),
        0xf202_0053, // fmv.d.x f0,x4
        read(0x100, 7),
        write(0x100, 5),
        read(3, 8),
        store(3, 9, 0) | 4,
        read(0x100, 11),
        flt,
        read(0x100, 12),
        write(0x100, 5),
        flt,
        read(0x100, 13),
        write(3, 0),
        read(0x100, 14),
        write(0x100, 5),
        i(7, 3, 0, 9, 0),
        read(0x100, 15),
        ECALL,
    ]);
    let r = check(
        &p,
        &[
            RESULT_REG,
            (3, 0x2000),
            (4, 0x7ff8_0000_0000_0000),
            (5, 0x4000),
            (9, 0x6000),
        ],
        Done(0),
    );
    let dirty = 0x8000_0002_0000_6000;
    let clean = 0x2_0000_4000;
    assert_eq!(&r.x[6..=8], &[0x2_0000_2000, dirty, 0]);
    assert_eq!(&r.x[11..=15], &[clean, dirty, clean, dirty, dirty]);
    assert_eq!(r.fcsr, 0);
    p.rvc = true;
    put(&mut p, PC, &[write(0x100, 5), 0xa000_2000, ECALL]);
    let r = check(&p, &[RESULT_REG, (5, 0x4000), (8, 0x6000)], Done(0));
    assert_eq!(r.sys.sstatus, 0x6000);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn atomic_aliases_reservation_and_privilege() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let lr = amo(2, 3, 0, 4, 0);
    let sc = amo(3, 3, 10, 5, 6);
    let regs = [
        RESULT_REG,
        (3, SATP),
        (4, VA),
        (5, 0x5000),
        (6, 42),
        (7, PC + 24),
        (8, 256),
    ];
    for (word, result) in [
        (SFENCE, 0),
        (0x100f, 0),
        (write(0x180, 3), 1),
        (write(0x180, 0), 1),
    ] {
        let p = paged(&[write(0x180, 3), lr, word, sc, ECALL], &[0x1407]);
        let r = check(&p, &regs, Done(result));
        assert_eq!(r.ram[0x5000 / 8], if result == 0 { 42 } else { 0 });
    }
    let p = paged(
        &[
            write(0x180, 3),
            write(0x141, 7),
            write(0x100, 8),
            lr,
            SRET,
            END,
            sc,
            ECALL,
        ],
        &[0x1407],
    );
    check(&p, &regs, Done(1));
    let mut p = paged(&[write(0x105, 0), write(0x180, 3), lr, END], &[0x1407]);
    put(&mut p, 0, &[sc, ECALL]);
    check(&p, &regs, Done(1));
    for (word, cause) in [
        (lr, 13),
        (amo(3, 3, 10, 4, 6), 15),
        (amo(0, 3, 10, 4, 6), 15),
    ] {
        let p = paged(&[write(0x180, 3), word], &[0x1417]);
        let r = check(&p, &regs, Trap(cause, VA));
        assert_eq!(r.ram[TABLE as usize / 8], 0x1417);
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn bare_bounds_and_superpage_data_after_sparse_pool_reset() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let ld = i(3, 3, 10, 4, 0);
    for va in [WINDOW + 0x5000, HIGH_HALF, RAM_SIZE as u64] {
        check(
            &bare(&[ld, store(3, 5, 10)]),
            &[(4, 0x5000), (5, va)],
            Trap(7, va),
        );
    }
    // First touch a 2 MiB mapping, fence and read a different 4 KiB
    // subpage. Force the shadow fallback on the first access only.
    let mut p = paged(
        &[write(0x180, 3), ld, SFENCE, i(3, 3, 11, 5, 0), ECALL],
        &[],
    );
    p.ram[0x3000 / 8] = 0x80000 | V | R;
    p.ram[0x200000 / 8] = 42;
    p.ram[0x3ffff8 / 8] = 43;
    let regs = [RESULT_REG, (3, SATP), (4, VA), (5, VA + 0x1ffff8)];
    let r = check(&p, &regs, Done(42));
    assert_eq!(r.x[11], 43);
    for large in [0, 1] {
        let mut m = Machine::new(&p, Backend::Shadow).unwrap();
        m.ctx().large_pages = large;
        for (reg, value) in regs {
            m.ctx().x[reg] = value;
        }
        m.ctx().exec.left = 1;
        assert_eq!(m.execute(BLOCK_WORDS).unwrap(), Stop::Budget);
        m.ctx().shadow_pages = SHADOW_TABLES;
        m.ctx().exec.left = BLOCK_LIMIT;
        m.vm.resume().unwrap();
        assert_eq!(m.execute(BLOCK_WORDS).unwrap(), Done(42));
        compare(&mut m, &r, Backend::Shadow);
        assert_eq!(m.ctx().paging.fallbacks, 1);
        assert_eq!(m.ctx().paging.large, large);
        assert_eq!(m.ctx().shadow_pages, 3 - large as usize);
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn superpage_upgrade_bounds_remap_and_revocation() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let ld = i(3, 3, 10, 4, 0);
    let other = i(3, 3, 11, 5, 0);
    let enable = write(0x180, 3);
    let regs = [(3, SATP), (4, VA), (5, VA + 0x1ffff8), RESULT_REG];
    let rw = 0x80000 | V | R | W;
    // Dirty the shared leaf from another subpage. Remap it to PA zero,
    // then revoke write permission at the same address.
    let mut p = paged(
        &[
            enable,
            ld,
            store(3, 5, 10),
            other,
            store(3, 6, 7),
            SFENCE,
            ld,
            store(3, 5, 10),
        ],
        &[],
    );
    p.ram[0x3000 / 8] = rw;
    p.ram[0x200000 / 8] = 42;
    p.ram[0] = 17;
    let mut args = regs.to_vec();
    args.extend([(6, 0x3000), (7, V | R)]);
    let r = check(&p, &args, Trap(15, VA + 0x1ffff8));
    assert_eq!((r.x[10], r.x[11]), (17, 42));

    // Two valid 2 MiB spans of one 1 GiB leaf, then the first byte past RAM.
    let mut p = paged(
        &[enable, ld, store(3, 5, 10), other, i(3, 3, 12, 6, 0)],
        &[],
    );
    p.ram[ROOT as usize / 8 + 5] = V | R | W;
    p.ram[0] = 123;
    let r = check(
        &p,
        &[(3, SATP), (4, VA), (5, VA + 0x3ffff8), (6, VA + 0x400000)],
        Trap(5, VA + 0x400000),
    );
    assert_eq!(r.x[11], 123);
    assert_eq!(r.ram[ROOT as usize / 8 + 5], V | R | W | sv39::A | sv39::D);
    // SRET must discard the supervisor data mapping before U reads it.
    let mut p = paged(&[enable, ld, write(0x141, 6), SRET], &[]);
    p.ram[0x3000 / 8] = rw;
    p.ram[ROOT as usize / 8 + 6] = V | X | U;
    put(&mut p, 0x6000, &[other]);
    check(
        &p,
        &[(3, SATP), (4, VA), (5, VA + 4096), (6, (6 << 30) + 0x6000)],
        Trap(13, VA + 4096),
    );
    for (access, flags) in [(SUM, U | R), (MXR, X)] {
        let mut p = paged(&[enable, write(0x100, 6), ld, write(0x100, 0), other], &[]);
        p.ram[0x3000 / 8] = 0x80000 | V | flags;
        check(
            &p,
            &[(3, SATP), (4, VA), (5, VA + 4096), (6, access.into())],
            Trap(13, VA + 4096),
        );
    }
}
