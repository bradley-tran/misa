use super::*;
use crate::{
    rv64::{
        board::{Boot, START, runner::execute, system::Board},
        tests::board::{ELF_SBI, OUTPUT, service},
    },
    sbi::{Event, SRST, TIME},
};
use sv39::Config;

fn fresh(backend: Backend, words: &[u32]) -> Board {
    let boot = Boot::supervisor(ELF_SBI).unwrap();
    let mut b = Board::reset(&boot, backend).unwrap();
    let at = (START - Config::SBI.base) as usize;
    let bytes = object::pod::bytes_of_slice(words);
    b.machine.vm.ram()[at..at + bytes.len()].copy_from_slice(bytes);
    b
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn supervisor_steps_match_the_interpreter() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let boot = Boot::supervisor(ELF_SBI).unwrap();
    for backend in Backend::ALL {
        let mut b = Board::reset(&boot, backend).unwrap();
        let mut r = Reference::sbi(&boot);
        let mut serial = Vec::new();
        for step in 0..512 {
            let expected = r.step().err().unwrap_or(Stop::Budget);
            b.machine.ctx().exec.left = 1;
            b.machine.vm.resume().unwrap();
            assert_eq!(
                b.machine.execute(1).unwrap(),
                expected,
                "{backend:?} step {step}"
            );
            let mut done = false;
            if expected == Stop::Sbi {
                let event = service(&mut r, &mut serial);
                assert_eq!(b.service(), event);
                if event == Some(Event::Console) {
                    assert!(serial.ends_with(&b.console.output));
                }
                done = event == Some(Event::Shutdown);
            }
            compare(&mut b.machine, &r, backend);
            if done {
                assert_eq!(serial, OUTPUT);
                break;
            }
            assert!(step < 511);
        }
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn repeat_boot_on_fresh_boards() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let boot = Boot::supervisor(ELF_SBI).unwrap();
    let mut first = None;
    for backend in Backend::ALL {
        for _ in 0..2 {
            let mut b = Board::reset(&boot, backend).unwrap();
            assert_eq!(b.machine.ctx().sys, boot.sys);
            assert_eq!(b.machine.ctx().x, boot.x);
            assert_eq!(b.machine.translations, 0);
            assert!(b.console.input.is_empty());
            assert_eq!(b.machine.vm.ram()[0x400000], 0);
            let mut serial = Vec::new();
            assert_eq!(execute(&mut b, &mut serial).unwrap(), Some(Event::Shutdown));
            assert_eq!(serial, OUTPUT);
            let ctx = b.machine.ctx();
            let s = ctx.sys;
            assert_eq!(ctx.sv39_fetch, 1);
            assert_eq!(
                (s.timer_interrupts, s.scause, s.sip(), s.deadline),
                (1, 1 << 63 | 5, 0, u64::MAX)
            );
            assert!(s.idle_ticks > 0);
            assert_eq!(
                s.time - s.idle_ticks,
                u64::from(BLOCK_LIMIT - ctx.exec.left)
            );
            let state = (ctx.exec.key, ctx.x, ctx.f, ctx.fcsr, ctx.reservation, s);
            // Three probes, two writes, arm, disarm and shutdown.
            assert_eq!(b.machine.returns, b.machine.translations + 8);
            let ram = b.machine.vm.ram();
            if let Some((ref previous, ref memory)) = first {
                assert_eq!(previous, &state);
                assert!(ram == memory);
            } else {
                first = Some((state, ram.to_vec()));
            }
            ram[0x400000] = 123;
            b.console.enqueue(b"stale").unwrap();
        }
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn cached_loop_delivers_and_rearms_from_user_mode() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    // Repeatedly return to a U-mode spin loop with global SIE clear. The
    // handler sets a second deadline, then shuts down on interrupt two.
    for backend in Backend::ALL {
        let mut b = fresh(
            backend,
            &[
                0xc010_22f3, // rdtime t0
                0x6f,        // j .
                0x73,        // stvec: set_timer or shutdown
                0x0003_0893, // mv a7,t1 (SRST)
                0x1020_0073, // sret
            ],
        );
        let c = b.machine.ctx();
        let start = 1u64 << 32;
        c.sys.time = start;
        c.sys.deadline = start + 64;
        c.sys.user = 1;
        c.sys.scounteren = 2;
        c.sys.vector_set = 1;
        c.sys.stvec = START + 8;
        c.sys.sie = 32;
        c.x[6] = SRST.into();
        c.x[10] = start + 128;
        c.x[11] = 0;
        c.x[17] = TIME.into();
        c.reservation = 3;
        assert_eq!(
            b.next_event().unwrap().unwrap(),
            Event::TimerSet(start + 128)
        );
        let c = b.machine.ctx();
        assert_eq!(c.x[5], start + 1);
        assert_eq!(
            (c.sys.time, c.sys.sip(), c.sys.sepc, c.reservation),
            (start + 65, 0, START + 4, 0)
        );
        assert_eq!(b.next_event().unwrap().unwrap(), Event::Shutdown);
        let c = b.machine.ctx();
        assert_eq!(c.sys.timer_interrupts, 2);
        assert_eq!(c.sys.time, start + 129);
        assert_eq!(c.sys.sstatus & u64::from(SPP), 0);
        assert_eq!(c.sys.scause, 1 << 63 | 5);
        assert_eq!(b.machine.returns, b.machine.translations + 2);
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn bare_checks_warm_aliases_and_atomic_bounds() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    for backend in Backend::ALL {
        let last = Config::SBI.base + u64::from(Config::SBI.bytes) - 8;
        for bad in [last + (1 << 39), Config::SBI.base - 8, last + 8, 0] {
            let mut b = fresh(
                backend,
                &[
                    amo(2, 3, 5, 3, 0), // lr.d
                    amo(3, 3, 6, 3, 7), // sc.d
                    i(3, 3, 8, 3, 0),   // load last aligned doubleword
                    i(3, 3, 9, 4, 0),   // out of range, possibly a warm alias
                ],
            );
            let c = b.machine.ctx();
            c.x[3] = last;
            c.x[4] = bad;
            c.x[7] = 42;
            assert_eq!(b.machine.execute(BLOCK_WORDS).unwrap(), Trap(5, bad));
            let c = b.machine.ctx();
            assert_eq!(c.x[5..9], [0, 0, 42, 42]);
            assert_eq!(c.sys.sepc, START + 12);
        }
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn superpage_aliases_share_the_last_frame_and_reservation() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let base = Config::SBI.base;
    let size = u64::from(Config::SBI.bytes);
    let root = START + 4096;
    let leaf = (base >> 2) | R | W | X | V;
    for backend in Backend::ALL {
        let mut b = fresh(
            backend,
            &[
                amo(2, 3, 5, 3, 0), // LR at the identity address
                amo(3, 3, 6, 4, 7), // SC at its high alias
                i(3, 3, 8, 4, 0),
                store(3, 4, 9),
                i(3, 3, 10, 3, 0),
                i(3, 3, 11, 4, 8), // same leaf, first byte outside RAM
            ],
        );
        let at = (root - base) as usize;
        for vpn in [2, 256] {
            let slot = at + vpn * 8;
            b.machine.vm.ram()[slot..slot + 8].copy_from_slice(&leaf.to_le_bytes());
        }
        let c = b.machine.ctx();
        c.sys.satp = sv39::MODE | (root >> 12);
        c.exec.key = HIGH_HALF + (START - base);
        c.x[3] = base + size - 8;
        c.x[4] = HIGH_HALF + size - 8;
        c.x[7] = 42;
        c.x[9] = 43;
        assert_eq!(
            b.machine.execute(BLOCK_WORDS).unwrap(),
            Trap(5, HIGH_HALF + size)
        );
        assert_eq!(b.machine.ctx().x[5..11], [0, 0, 42, 42, 43, 43]);
        assert_eq!(b.machine.vm.ram()[at + 16] & 0xc0, 0x40);
        assert_eq!(b.machine.vm.ram()[at + 2048] & 0xc0, 0xc0);
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn terminal_events_and_failed_fetches() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    for (word, reason, expected) in [
        (0x73, 0, Ok(Event::Reboot)),
        (0x73, 1, Err("system failure")),
        (0x0010_0073, 0, Err("unhandled exception")),
        (0x6f, 0, Err("block limit")),
    ] {
        let mut b = fresh(Backend::Shadow, &[word]);
        let c = b.machine.ctx();
        c.x[10] = 1;
        c.x[11] = reason;
        c.x[17] = SRST.into();
        let got = execute(&mut b, &mut Vec::new());
        match expected {
            Ok(reset) => assert_eq!(got.unwrap(), Some(reset)),
            Err(message) => assert!(got.unwrap_err().contains(message)),
        }
    }
    let mut b = fresh(Backend::Shadow, &[0x6f]);
    let c = b.machine.ctx();
    c.sys.deadline = 1;
    c.sys.sie = 32;
    c.sys.sstatus = 2;
    assert_eq!(
        b.machine.execute(BLOCK_WORDS).unwrap(),
        Trap(1 << 63 | 5, 0)
    );
    drop(b);
    let mut b = fresh(Backend::Tlb256, &[0x0010_0073]);
    let c = b.machine.ctx();
    c.sys.vector_set = 1; // handler at PA zero is outside board RAM
    c.exec.left = 10;
    assert_eq!(b.next_event().unwrap().unwrap(), Event::Budget);
    assert_eq!(b.machine.ctx().sys.time, 10);
    assert_eq!(b.machine.ctx().sys.scause, 1);
    assert_eq!(b.machine.returns, 2);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn timer_stop_requires_service_and_the_matching_return() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    for backend in Backend::ALL {
        let boot = Boot::supervisor(ELF_SBI).unwrap();
        let mut b = Board::reset(&boot, backend).unwrap();
        b.machine.ctx().timer.enabled = 1;
        let mut log = Vec::new();
        assert_eq!(execute(&mut b, &mut log).unwrap(), None);
        assert_eq!(log, b"Sv39 active\n");
        let c = b.machine.ctx();
        assert_eq!(c.exec.key, c.timer.interrupted);
        assert_eq!(c.timer.rearmed, u64::MAX);
        assert_eq!(c.sys.timer_interrupts, 1);
        drop(b);
        for (program, eid, reason) in [
            (&[0x73][..], SRST, "before timer"),
            (&[0x73, 0x6f], TIME, "block limit"), // rearm, no SRET
            (&[0x10200073], TIME, "block limit"), // SRET, no rearm
        ] {
            let mut b = fresh(backend, program);
            let c = b.machine.ctx();
            c.timer.enabled = 1;
            c.sys.sie = 32;
            c.sys.sstatus = 2;
            c.sys.deadline = 0;
            c.sys.vector_set = 1;
            c.sys.stvec = START;
            c.exec.left = 10;
            c.x[10] = if eid == TIME { 100 } else { 0 };
            c.x[11] = 0;
            c.x[17] = u64::from(eid);
            assert!(
                execute(&mut b, &mut Vec::new())
                    .unwrap_err()
                    .contains(reason)
            );
        }
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn uart_and_compressed_plic_transfers_match_independent_steps() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let boot = Boot::supervisor(ELF_SBI).unwrap();
    for backend in Backend::ALL {
        // Store 0xff in UART scratch, read signed and unsigned, then C.SW
        // and C.LW on IRQ 10's priority register. End on an invalid width.
        let code = [
            store(0, 3, 4),
            i(3, 0, 5, 3, 0),
            i(3, 4, 6, 3, 0),
            0x4008_c004,
            i(3, 2, 7, 3, -7),
        ];
        let mut b = fresh(backend, &code);
        let mut r = Reference::sbi(&boot);
        let at = (START - Config::SBI.base) as usize;
        object::pod::bytes_of_slice_mut(&mut r.ram)[at..at + code.len() * 4]
            .copy_from_slice(object::pod::bytes_of_slice(&code));
        r.x[3] = sv39::UART_BASE + 7;
        r.x[4] = 255;
        r.x[8] = sv39::PLIC_BASE + 40;
        r.x[9] = 6;
        b.machine.ctx().x = r.x;
        for (step, (addr, size, store)) in [
            (r.x[3], 1, true),
            (r.x[3], 1, false),
            (r.x[3], 1, false),
            (r.x[8], 4, true),
            (r.x[8], 4, false),
        ]
        .into_iter()
        .enumerate()
        {
            b.machine.ctx().exec.left = 1;
            b.machine.vm.resume().unwrap();
            assert_eq!(r.step(), Err(Stop::Mmio));
            assert_eq!(r.mmio, Some((addr, size, store)));
            assert_eq!(b.machine.execute(1).unwrap(), Stop::Mmio);
            assert_eq!(u64::from(b.machine.ctx().mmio_pa), addr);
            b.complete_mmio().unwrap();
            match step {
                1 => r.x[5] = u64::MAX,
                2 => r.x[6] = 255,
                4 => r.x[10] = 6,
                _ => {}
            }
            r.pc += if size == 4 { 2 } else { 4 };
            compare(&mut b.machine, &r, backend);
        }
        assert_eq!(r.step(), Err(Trap(5, sv39::UART_BASE)));
        b.machine.ctx().exec.left = 1;
        b.machine.vm.resume().unwrap();
        assert_eq!(b.machine.execute(1).unwrap(), Trap(5, sv39::UART_BASE));
        compare(&mut b.machine, &r, backend);
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn sv39_remaps_uart_to_ram_after_remote_fence() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let root = START + 4096;
    let data = START + 8192;
    let base = Config::SBI.base;
    let uart_pte = (sv39::UART_BASE >> 2) | R | W | V;
    for backend in Backend::ALL {
        // x3 = UART line status, x4 = leaf PTE, x5 = new PTE.
        // Warm the same VA as RAM, expose MMIO, then restore RAM.
        let mut b = fresh(
            backend,
            &[
                i(3, 4, 6, 3, 0),
                store(3, 4, 7),
                0x73,
                i(3, 4, 8, 3, 0),
                store(3, 4, 5),
                0x00100513,
                0x73,
                i(3, 4, 9, 3, 0),
                END,
            ],
        );
        let pa = |address| (address - base) as usize;
        let leaf = root + 2 * 4096;
        let rw = V | R | W;
        let ram_pte = (data >> 2) | rw;
        for (at, pte) in [
            (root + 16, (base >> 2) | rw | X),
            (root, ((root + 4096 * 3) >> 2) | V),
            (root + 4096 * 3, (leaf >> 2) | V),
            (leaf, ram_pte),
        ] {
            b.machine.vm.ram()[pa(at)..pa(at) + 8].copy_from_slice(&pte.to_le_bytes());
        }
        b.machine.vm.ram()[pa(data) + 5] = 0x21;
        let c = b.machine.ctx();
        c.sys.satp = sv39::MODE | (root >> 12);
        c.x[3] = 5;
        c.x[4] = leaf;
        c.x[5] = ram_pte;
        c.x[7] = uart_pte;
        c.x[10] = 1;
        c.x[11] = 0;
        c.x[16] = 1;
        c.x[17] = sv39::RFENCE;
        assert!(
            b.next_event()
                .unwrap_err()
                .contains("scause=0x0000000000000003")
        );
        let c = b.machine.ctx();
        assert_eq!((c.x[6], c.x[8], c.x[9]), (0x21, 0x60, 0x21));
        assert_eq!(b.devices.uart_accesses, 1);
        assert_eq!(b.devices.plic_accesses, 0);
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn disk_mmio_matches_interpreter_and_rejects_byte_loads() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let boot = Boot::prepare(ELF_SBI, Some("root=dk0 -s")).unwrap();
    assert!(Board::reset(&boot, Backend::Shadow).is_err());
    let words = [i(3, 2, 5, 3, 0), i(3, 6, 6, 3, 0x100), i(3, 4, 7, 3, 0)];
    for backend in Backend::ALL {
        let mut b = Board::with_disk(
            &boot,
            backend,
            Some(crate::devices::scratch()),
            crate::rv64::program::Cache::Classic,
        )
        .unwrap();
        let mut r = Reference::sbi(&boot);
        let at = (START - Config::SBI.base) as usize;
        let code = object::pod::bytes_of_slice(&words);
        object::pod::bytes_of_slice_mut(&mut r.ram)[at..at + code.len()].copy_from_slice(code);
        b.machine.vm.ram()[at..at + code.len()].copy_from_slice(code);
        r.x[3] = sv39::BLOCK_BASE;
        b.machine.ctx().x = r.x;
        for (rd, offset, value) in [(5, 0, 0x74726976), (6, 0x100, 65536)] {
            b.machine.ctx().exec.left = 1;
            b.machine.vm.resume().unwrap();
            assert_eq!(r.step(), Err(Stop::Mmio));
            assert_eq!(r.mmio, Some((sv39::BLOCK_BASE + offset, 4, false)));
            assert_eq!(b.machine.execute(1).unwrap(), Stop::Mmio);
            b.complete_mmio().unwrap();
            r.pc += 4;
            r.x[rd] = value;
            compare(&mut b.machine, &r, backend);
        }
        b.machine.ctx().exec.left = 1;
        b.machine.vm.resume().unwrap();
        assert_eq!(r.step(), Err(Trap(5, sv39::BLOCK_BASE)));
        assert_eq!(b.machine.execute(1).unwrap(), Trap(5, sv39::BLOCK_BASE));
        compare(&mut b.machine, &r, backend);
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn software_pending_wakes_wfi_and_external_has_priority() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let boot = Boot::supervisor(ELF_SBI).unwrap();
    for backend in Backend::ALL {
        let words = [
            0x73, 0x10500073, 0x144022f3, 0x10016073, 0x6f, 0x14202373, 0xc00023f3,
        ];
        let mut b = fresh(backend, &words);
        let mut r = Reference::sbi(&boot);
        let at = (START - Config::SBI.base) as usize;
        object::pod::bytes_of_slice_mut(&mut r.ram)[at..at + words.len() * 4]
            .copy_from_slice(object::pod::bytes_of_slice(&words));
        r.x[10] = 1;
        r.x[11] = 0;
        r.x[17] = sv39::IPI;
        r.sys.deadline = 100;
        r.sys.sie = 0x222;
        r.sys.vector_set = 1;
        r.sys.stvec = START + 20;
        b.machine.ctx().sys = r.sys;
        b.machine.ctx().x = r.x;
        for step in 0..6 {
            if step == 3 {
                r.sys.pending |= 0x200;
                b.machine.ctx().sys.pending |= 0x200;
            }
            b.machine.ctx().exec.left = 1;
            b.machine.vm.resume().unwrap();
            let expected = r.step().err().unwrap_or(Stop::Budget);
            assert_eq!(b.machine.execute(1).unwrap(), expected);
            if expected == Stop::Sbi {
                assert_eq!(b.service(), None);
                r.sys.pending = 2;
                r.x[10] = 0;
            }
            compare(&mut b.machine, &r, backend);
        }
        assert_eq!((r.x[5], r.x[6], r.x[7]), (2, (1 << 63) | 9, 6));
        assert_eq!(r.sys.idle_ticks, 0);
    }
}
