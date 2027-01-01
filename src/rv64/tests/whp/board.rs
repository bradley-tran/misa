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
            assert_eq!(execute(&mut b, &mut serial).unwrap(), Event::Shutdown);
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
        assert_eq!(b.next_event().unwrap(), Event::TimerSet(start + 128));
        let c = b.machine.ctx();
        assert_eq!(c.x[5], start + 1);
        assert_eq!(
            (c.sys.time, c.sys.sip(), c.sys.sepc, c.reservation),
            (start + 65, 0, START + 4, 0)
        );
        assert_eq!(b.next_event().unwrap(), Event::Shutdown);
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
            Ok(reset) => assert_eq!(got.unwrap(), reset),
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
    assert_eq!(b.next_event().unwrap(), Event::Budget);
    assert_eq!(b.machine.ctx().sys.time, 10);
    assert_eq!(b.machine.ctx().sys.scause, 1);
    assert_eq!(b.machine.returns, 2);
}
