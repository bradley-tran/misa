use super::*;

const FENCE_I: u32 = 0x100f;
const AQ: u32 = 1 << 26;
const RL: u32 = 1 << 25;

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn compiled_atomics() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    check(&Image::load(ATOMICS).unwrap(), &[], Done(ATOMIC_RESULT));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn all_amos_both_widths_and_neighboring_words() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    for (f, offset) in [(2, 0), (2, 4), (3, 0)] {
        let mut code = Vec::new();
        for (n, op) in [0, 1, 4, 8, 12, 16, 20, 24, 28].into_iter().enumerate() {
            code.push(store(3, 5, 6)); // restore both halves before each AMO
            code.push(amo(op, f, 10 + n as u32, 3, 4) | AQ | RL);
            code.push(i(3, 3, 19 + n as u32, 5, 0));
        }
        code.extend([
            amo(0, f, 4, 3, 4), // rd == rs2
            amo(1, f, 3, 3, 4), // rd == rs1
            END,
        ]);
        let p = image(ENTRY, &code, &[(HIGH_HALF, R | W, &[])]);
        for (old, rhs) in [
            (0x8000_0000_8000_0003, 0x7fff_ffff_0000_0005),
            (0x7fff_ffff_7fff_fffe, 0x8000_0000_8000_0000),
            (u64::MAX, 1),
        ] {
            let r = check(
                &p,
                &[(3, HIGH_HALF + offset), (4, rhs), (5, HIGH_HALF), (6, old)],
                Trap(3, ENTRY + 4 * (code.len() - 1) as u64),
            );
            let mask = if f == 2 { u32::MAX as u64 } else { u64::MAX };
            let shift = offset * 8;
            let expected = if f == 2 {
                (old >> shift) as i32 as u64
            } else {
                old
            };
            assert_eq!(r.x[10..19], [expected; 9]);
            assert_eq!(
                r.x[19] >> shift & mask,
                (old >> shift).wrapping_add(rhs) & mask
            );
            assert_eq!(r.x[20] >> shift & mask, rhs & mask);
            for &after in &r.x[19..28] {
                assert_eq!((after ^ old) & !(mask << shift), 0);
            }
        }
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn reservation_lifetime_and_physical_aliases() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    for f in [2, 3] {
        let lr = amo(2, f, 0, 3, 0) | AQ;
        let mut code = vec![
            lr,
            0x0f,                                     // FENCE
            FENCE_I | 0xfff0_0000 | 3 << 15 | 4 << 7, // unused fields
            amo(3, f, 10, 5, 4) | RL,                 // same PA through a different VA
            amo(3, f, 11, 3, 4),
            amo(2, f, 12, 3, 0),
            amo(3, 5 - f, 13, 3, 4), // wrong width
            amo(3, f, 14, 3, 4),     // already consumed
            lr,
            amo(3, f, 15, 6, 4), // different physical address
            lr,
            amo(2, f, 0, 6, 0), // replace LR
            amo(3, f, 16, 3, 4),
            lr,
            amo(1, f, 0, 6, 4),
            amo(3, f, 17, 3, 4),
        ];
        for size in 0..4 {
            code.extend([lr, store(size, 6, 4), amo(3, f, 18 + size, 3, 4)]);
        }
        code.extend([lr, amo(3, f, 4, 3, 4), END]);
        let mut p = image(ENTRY, &code, &[(0, R | W, &[]), (HIGH_HALF, R | W, &[])]);
        let alias = leaf(&p.ram, HIGH_HALF);
        p.ram[alias] = p.ram[leaf(&p.ram, 0)];
        let value = 0x1234_5678_8000_0001;
        let r = check(
            &p,
            &[(3, 0), (4, value), (5, HIGH_HALF), (6, 8)],
            Trap(3, ENTRY + 4 * (code.len() - 1) as u64),
        );
        assert_eq!((r.x[10], r.x[11], r.x[4]), (0, 1, 0));
        assert_eq!(r.x[12], if f == 2 { value as i32 as u64 } else { value });
        assert_eq!(r.x[13..22], [1; 9]);
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn atomic_faults_and_illegal_encodings() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let ro = HIGH_HALF + 4096;
    let lr = amo(2, 3, 0, 5, 0);
    for f in [2, 3] {
        for op in [2, 3, 0] {
            let word = amo(op, f, 0, 3, 0);
            let p = image(ENTRY, &[lr, word], &[(ro, R, &[])]);
            let misaligned = if f == 2 { 2 } else { 4 };
            for (va, cause) in [
                (ro + misaligned, if op == 2 { 4 } else { 6 }),
                (ENTRY, if op == 2 { 13 } else { 15 }), // X only
                (DATA_VA, if op == 2 { 13 } else { 15 }), // unmapped
                (ro.wrapping_add(WINDOW), if op == 2 { 13 } else { 15 }),
            ] {
                let r = check(&p, &[(3, va), (5, ro)], Trap(cause, va));
                assert_eq!(r.pc, ENTRY + 4);
                assert_eq!(r.reservation, None);
            }
            if op != 2 {
                // Even SC without LR must check permissions.
                let p = image(ENTRY, &[amo(op, f, 3, 3, 0)], &[(ro, R, &[])]);
                let r = check(&p, &[(3, ro)], Trap(15, ro));
                assert_eq!(r.x[3], ro);
            }
        }
    }
    for word in [
        amo(2, 2, 0, 3, 1), // LR with nonzero rs2
        amo(2, 3, 0, 3, 1),
        amo(5, 3, 0, 3, 0),
        amo(0, 1, 0, 3, 0),
        amo(1, 4, 0, 3, 0),
    ] {
        let p = image(ENTRY, &[lr, word], &[(ro, R, &[])]);
        check(&p, &[(3, 1), (5, ro)], Trap(2, word.into()));
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn fence_i_refetches_the_next_block_and_retains_data() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    check_fence_i(false, i(0x13, 0, 10, 0, 2).into());
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn fence_i_refetches_two_compressed_instructions_in_place_of_one_word() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    check_fence_i(true, 0x0505_4505); // c.li a0,1 / c.addi a0,1
}

fn check_fence_i(rvc: bool, patch: u64) {
    // First warm the block at +12, then patch its first instruction
    // through a synthetic RW alias. ELF code remains immutable.
    let code = [
        0x00c0_006f, // j +12
        store(2, 3, 4),
        FENCE_I,
        i(0x13, 0, 10, 0, 1),
        0xfe55_0ae3,      // beq a0,x5,-12
        i(3, 2, 6, 3, 0), // same data translation as the store
        0x73,
    ];
    let mut p = program(
        ENTRY,
        object::pod::bytes_of_slice(&code),
        rvc,
        &[(HIGH_HALF, R | W, &[])],
    );
    let alias = leaf(&p.ram, HIGH_HALF);
    p.ram[alias] = (p.ram[leaf(&p.ram, ENTRY)] & !X) | R | W;
    let regs = [
        (3, HIGH_HALF + 12),
        (4, patch),
        (5, 1),
        (17, RESULT_CALL.into()),
    ];
    let r = check(&p, &regs, Done(2));
    assert_eq!(r.x[6], patch);
    for backend in Backend::ALL {
        let mut m = Machine::new(&p, backend).unwrap();
        for (reg, value) in regs {
            m.ctx().x[reg] = value;
        }
        assert_eq!(m.execute(BLOCK_WORDS).unwrap(), Done(2));
        assert_eq!(m.ctx().exec.refills, 1);
        assert_eq!((m.translations, m.returns, m.vm.cache.flushes), (5, 6, 0));
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn reservation_survives_budget_and_eviction_but_not_traps() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let lr = amo(2, 3, 0, 3, 0);
    let p = image(
        ENTRY,
        &[lr, amo(3, 3, 10, 3, 4), 0x73],
        &[(DATA_VA, R | W, &[])],
    );
    for backend in Backend::ALL {
        let mut m = Machine::new(&p, backend).unwrap();
        let c = m.ctx();
        c.x[3] = DATA_VA;
        c.x[4] = 42;
        c.x[17] = RESULT_CALL.into();
        c.exec.left = 1;
        assert_eq!(m.execute(BLOCK_WORDS).unwrap(), Stop::Budget);
        assert_ne!(m.ctx().reservation, 0);
        m.vm.cache.exhaust(true);
        m.ctx().exec.left = 2;
        m.vm.resume().unwrap();
        assert_eq!(m.execute(BLOCK_WORDS).unwrap(), Done(0));
        assert_eq!(m.ctx().reservation, 0);
        assert_eq!(m.ctx().exec.left, 0);
        assert_eq!((m.translations, m.returns, m.vm.cache.flushes), (3, 5, 1));
    }
    let pages = [(DATA_VA, R | W, &[][..])];
    let regs = [(3, DATA_VA)];
    for (word, stop) in [
        (END, Trap(3, ENTRY + 4)),
        (0x73, Trap(9, 0)),
        (i(3, 3, 0, 0, 0), Trap(13, 0)),
        (store(2, 0, 0), Trap(15, 0)),
        (0xffff_ffff, Trap(2, 0xffff_ffff)),
    ] {
        let r = check(&image(ENTRY, &[lr, word], &pages), &regs, stop);
        assert_eq!(r.reservation, None);
    }
    check(
        &image(ENTRY + 4092, &[lr], &pages),
        &regs,
        Trap(12, ENTRY + 4096),
    );
}
