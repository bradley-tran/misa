use super::super::program::Machine;
use super::*;
use crate::machine::WHP;
use Stop::{Result as Done, Trap};

mod atomics;
mod board;
mod compressed;
mod float;
mod reuse;
mod supervisor;

const END: u32 = 0x0010_0073; // EBREAK
const DATA_VA: u64 = (HIGH + STATE) as u64;

fn i(op: u32, f: u32, rd: u32, rs: u32, imm: i32) -> u32 {
    (imm as u32) << 20 | rs << 15 | f << 12 | rd << 7 | op
}

fn store(f: u32, base: u32, reg: u32) -> u32 {
    reg << 20 | base << 15 | f << 12 | 0x23
}

fn image(pc: u64, code: &[u32], pages: &[(u64, u64, &[u8])]) -> Image {
    program(pc, object::pod::bytes_of_slice(code), false, pages)
}

fn program(pc: u64, bytes: &[u8], rvc: bool, pages: &[(u64, u64, &[u8])]) -> Image {
    let mut b = Builder::default();
    b.segment(pc, bytes.len() as u64, X, bytes).unwrap();
    for &(va, perm, data) in pages {
        b.segment(va, PAGE as u64, perm, data).unwrap();
    }
    b.finish(pc, rvc)
}

fn compare(m: &mut Machine, r: &Reference, backend: Backend) {
    let ctx = m.ctx();
    assert_eq!(ctx.exec.key, r.pc, "{backend:?} PC after {:?}", r.word);
    assert_eq!(
        ctx.sys, r.sys,
        "{backend:?} supervisor state at PC {:#x} after {:x?}",
        r.pc, r.word
    );
    assert_eq!(
        ctx.reservation,
        r.reservation
            .map_or(0, |(pa, width)| pa as u32 | width.ilog2()),
        "{backend:?} reservation at PC {:#x}, word {:x?}",
        r.pc,
        r.word
    );
    assert_eq!(
        ctx.x, r.x,
        "{backend:?} registers at PC {:#x}, word {:x?}",
        r.pc, r.word
    );
    assert_eq!(
        ctx.f, r.f,
        "{backend:?} FP registers at PC {:#x}, word {:x?}",
        r.pc, r.word
    );
    assert_eq!(
        ctx.fcsr, r.fcsr,
        "{backend:?} fcsr at PC {:#x}, word {:x?}",
        r.pc, r.word
    );
    let actual = m.vm.ram();
    let expected = object::pod::bytes_of_slice(&r.ram);
    if actual != expected {
        let i = actual
            .iter()
            .zip(expected)
            .position(|(a, b)| a != b)
            .unwrap();
        panic!(
            "{backend:?} PC {:#x} RAM at PA {:#x}: {} vs {}",
            r.pc,
            r.sys.config.base + i as u64,
            actual[i],
            expected[i]
        );
    }
}

fn check(image: &Image, regs: &[(usize, u64)], expected: Stop) -> Reference {
    let mut last = None;
    // Also run supervisor programs with the benchmark-only shadow policy.
    for (backend, large) in Backend::ALL
        .into_iter()
        .map(|b| (b, 0))
        .chain(image.supervisor.then_some((Backend::Shadow, 1)))
    {
        let mut r = Reference::new(image);
        for &(reg, n) in regs {
            r.x[reg] = n;
        }
        let mut m = Machine::new(image, backend).unwrap();
        m.ctx().large_pages = large;
        m.ctx().x = r.x;
        let initial = r.x;
        for step in 0..10_000 {
            let pc = r.pc;
            let stop = r.step().err();
            m.vm.context().left = 1;
            m.vm.resume().unwrap();
            let got = m.execute(1).unwrap();
            assert_eq!(
                got,
                stop.unwrap_or(Stop::Budget),
                "{backend:?} PC {pc:#x}, word {:x?}",
                r.word
            );
            compare(&mut m, &r, backend);
            if let Some(stop) = stop {
                assert_eq!(stop, expected);
                break;
            }
            assert!(step < 9_999, "reference timed out");
        }
        drop(m);
        let mut cached = Machine::new(image, backend).unwrap();
        cached.ctx().large_pages = large;
        cached.ctx().x = initial;
        assert_eq!(cached.execute(BLOCK_WORDS).unwrap(), expected);
        compare(&mut cached, &r, backend);
        assert_eq!(cached.returns, cached.translations + 1);
        last = Some(r);
    }
    last.unwrap()
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn compiled_checksum() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    check(&Image::load(ELF).unwrap(), &[], Done(CHECKSUM));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn integer_and_m_extension_boundaries() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let mut words = vec![0x8000_02b7, 0xffff_f317, 0x0000_000f, 0x0000_0013];
    for f in 0..8 {
        for high in [0, 1, 32] {
            if high == 32 && f != 0 && f != 5 {
                continue;
            }
            words.push(i(0x33, f, 10, 3, high * 32 + 4));
            if matches!(f, 0 | 5) || high == 0 && f == 1 || high == 1 && f >= 4 {
                words.push(i(0x3b, f, 11, 3, high * 32 + 4));
            }
        }
        if matches!(f, 1 | 5) {
            for amount in [0, 31, 32, 63] {
                for extra in [0, 1024] {
                    if f == 1 && extra != 0 {
                        continue;
                    }
                    words.push(i(0x13, f, 12, 3, extra + amount));
                    if amount < 32 {
                        words.push(i(0x1b, f, 12, 3, extra + amount));
                    }
                }
            }
        } else {
            words.push(i(0x13, f, 12, 3, -123));
        }
    }
    words.extend([i(0x1b, 0, 3, 3, -1), i(0x13, 0, 0, 3, 1), END]);
    let program = image(ENTRY, &words, &[]);
    for (a, b) in [
        (1 << 63, u64::MAX),
        (0x8000_0000, 0xffff_ffff),
        (u64::MAX, 0),
        (0x1234_5678_8000_0001, 1 << 32),
        (0xfedc_ba98_7654_3210, 0x8000_0000_0000_003f),
        (0x7fff_ffff_ffff_ffff, 32),
        (3, 0xffff_ffff_ffff_fffe),
    ] {
        check(
            &program,
            &[(3, a), (4, b)],
            Trap(3, ENTRY + 4 * (words.len() - 1) as u64),
        );
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn high_half_fetch_dispatch_collisions_and_branch_targets() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let high = 0xffff_ffff_0001_0000;
    let other = [i(0x67, 0, 0, 3, 0)];
    // Same slot, identical low 32-bit PC, JALR rd == rs1 and odd target.
    let p = image(
        ENTRY,
        &[i(0x67, 0, 3, 3, 0), END],
        &[(high, X, object::pod::bytes_of_slice(&other))],
    );
    check(&p, &[(3, high + 1)], Trap(3, ENTRY + 4));
    for (f, taken) in [
        (0, false),
        (1, true),
        (4, true),
        (5, false),
        (6, false),
        (7, true),
    ] {
        let branch = 4 << 20 | 3 << 15 | f << 12 | 0x163; // +2, misaligned when taken
        let p = image(high, &[branch, END], &[]);
        check(
            &p,
            &[(3, 1 << 63), (4, 1)],
            if taken {
                Trap(0, high + 2)
            } else {
                Trap(3, high + 4)
            },
        );
    }
    let p = image(high, &[i(0x67, 0, 3, 3, 0)], &[]);
    let r = check(&p, &[(3, ENTRY + 3)], Trap(0, ENTRY + 2));
    assert_eq!(r.x[3], ENTRY + 3);
    check(&p, &[(3, WINDOW + ENTRY)], Trap(12, WINDOW + ENTRY));
    check(&image(high, &[0x0020_00ef], &[]), &[], Trap(0, high + 2));
    // Jump forward across a page, then backward to the skipped breakpoint.
    let p = image(high + 4088, &[0x0080_00ef, END, 0xffdf_f06f], &[]);
    let r = check(&p, &[], Trap(3, high + 4092));
    assert_eq!(r.x[1], high + 4092);
    check(
        &image(high + 4092, &[0x13], &[]),
        &[],
        Trap(12, high + 4096),
    );
    check(&image(u64::MAX - 3, &[0x13], &[]), &[], Trap(12, 0));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn data_widths_aliases_and_first_dirty_store() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let mut code = Vec::new();
    for f in 0..=6 {
        code.push(i(3, f, 10 + f, 3, 0));
    }
    for f in 0..4 {
        code.push(store(f, 3, 4));
        code.push(i(3, 3, 17 + f, 3, 0));
    }
    // Three virtual pages share both the low 32 bits and every TLB index.
    code.extend([
        i(3, 3, 21, 5, 0),
        i(3, 3, 22, 6, 0),
        i(3, 3, 23, 3, 0),
        store(3, 6, 4),
        END,
    ]);
    let low = STATE as u64;
    let high = HIGH_HALF + low;
    let p = image(
        ENTRY,
        &code,
        &[
            (DATA_VA, R | W, &[0x80, 0x90, 0xab, 0xcd, 1, 2, 3, 4]),
            (low, R, &[9]),
            (high, R | W, &[13]),
        ],
    );
    let value = 0x1234_5678_9abc_def0;
    let r = check(
        &p,
        &[(3, DATA_VA), (4, value), (5, low), (6, high)],
        Trap(3, ENTRY + 4 * (code.len() - 1) as u64),
    );
    assert_eq!(&r.x[21..24], &[9, 13, value]);
    // Access through a wrapped address in the very last VPN.
    let p = image(
        ENTRY,
        &[i(3, 3, 3, 0, -8), END],
        &[(u64::MAX - 4095, R, &[])],
    );
    check(&p, &[], Trap(3, ENTRY + 4));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn faults_do_not_alias_cached_or_partition_memory() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let ro = HIGH_HALF + 4096;
    let load = i(3, 3, 0, 3, 0);
    let write = store(3, 3, 4);
    for (word, va, cause) in [
        (load, ENTRY, 13),
        (load, DATA_VA, 13),
        (write, (HIGH + CODE_CACHE) as u64, 15),
        (write, (HIGH + SHADOW) as u64, 15),
        (write, (HIGH + RAM) as u64, 15),
        (load, ro + 1, 4),
        (write, ro + 4, 6),
        (load, WINDOW + 4096, 13),
    ] {
        let p = image(ENTRY, &[i(0x13, 0, 4, 0, 1), word], &[(ro, R, &[1])]);
        let r = check(&p, &[(3, va)], Trap(cause, va));
        assert_eq!(r.pc, ENTRY + 4);
    }
    let p = image(ENTRY, &[load, write], &[(ro, R, &[1])]);
    check(&p, &[(3, ro)], Trap(15, ro));
    for (op, cause) in [(i(3, 3, 7, 5, 0), 13), (store(3, 5, 4), 15)] {
        // Noncanonical bits must be checked even on a warm writable hit.
        let p = image(ENTRY, &[write, op], &[(DATA_VA, R | W, &[])]);
        check(
            &p,
            &[(3, DATA_VA), (5, WINDOW + DATA_VA)],
            Trap(cause, WINDOW + DATA_VA),
        );
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn terminal_exceptions_and_unsupported_encodings() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    for word in [
        0x200f,
        0x2f,
        0x0400_0053, // FADD.H
        0x3000_1073,
        0x0200_101b,
        0x0200_103b,
        0x0001,
        0xffff_ffff,
    ] {
        check(
            &image(ENTRY, &[i(0x13, 0, 5, 0, -1), word], &[]),
            &[],
            Trap(2, word as u64),
        );
    }
    check(
        &image(ENTRY, &[0x73], &[]),
        &[(17, (1 << 32) | u64::from(RESULT_CALL))],
        Trap(9, 0),
    );
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn capacity_eviction_budget_and_checked_shadow_fallback() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let p = image(
        ENTRY,
        &[store(3, 3, 4), i(3, 3, 10, 3, 0), 0x73],
        &[(DATA_VA, R | W, &[])],
    );
    for backend in Backend::ALL {
        let mut m = Machine::new(&p, backend).unwrap();
        m.vm.cache.exhaust(true);
        let ctx = m.ctx();
        ctx.shadow_pages = SHADOW_TABLES;
        ctx.x[3] = DATA_VA;
        ctx.x[4] = u64::MAX;
        ctx.x[17] = RESULT_CALL.into();
        assert_eq!(m.execute(BLOCK_WORDS).unwrap(), Done(u64::MAX));
        assert_eq!(m.vm.cache.flushes, 1);
        if backend.is_shadow() {
            assert_eq!(m.ctx().exec.faults, 2);
        }
        drop(m);
        let mut spin = Machine::new(&image(ENTRY, &[0x6f], &[]), backend).unwrap();
        assert_eq!(spin.execute(BLOCK_WORDS).unwrap(), Stop::Budget);
        assert_eq!(spin.translations, 1);
        assert_eq!(spin.returns, 2);
    }
}
