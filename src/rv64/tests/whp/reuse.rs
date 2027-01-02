//! Synthetic SBI boots with ordinary 64-instruction translation limits.
//! Single-instruction blocks also allow a clock-exact interpreter comparison.
use super::*;
use crate::rv64::program::Cache;
use sv39::{A, Config, MODE, System};

const BASE: u64 = Config::SBI.base;
const PC: u64 = BASE + 0x1000;
const ROOT: u64 = BASE + 0x2000;
const SFENCE: u32 = 0x1200_0073;
const FENCE_I: u32 = 0x100f;
const SATP: u32 = 0x1801_9073; // csrw satp,x3
const RWX: u64 = V | R | W | X;

fn initial(words: &[u32]) -> Reference {
    let mut r = Reference::new(&Image {
        entry: PC,
        supervisor: true,
        rvc: true,
        ram: vec![0; RAM_SIZE / 8],
    });
    r.sys = System {
        config: Config {
            bytes: RAM_SIZE as u32,
            ..Config::SBI
        },
        deadline: u64::MAX,
        ..Default::default()
    };
    let code = object::pod::bytes_of_slice(words);
    object::pod::bytes_of_slice_mut(&mut r.ram)[PAGE..PAGE + code.len()].copy_from_slice(code);
    r
}

fn machine(r: &Reference, backend: Backend, cache: Cache, blocks: u32) -> Machine {
    let mut m = Machine::start(r.pc, true, true, r.sys, backend, cache).unwrap();
    m.vm.ram()
        .copy_from_slice(object::pod::bytes_of_slice(&r.ram));
    m.ctx().x = r.x;
    m.ctx().exec.left = blocks;
    m
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn l1_collisions_charge_each_hit_once_and_poll_the_timer() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let alias = PC + 0x4000;
    assert_eq!(dispatch_slot(PC), dispatch_slot(alias));
    assert_ne!(Rv64Block::slot(PC), Rv64Block::slot(alias));
    for backend in Backend::ALL {
        for cache in [Cache::Classic, Cache::Large, Cache::Reuse] {
            let mut r = initial(&[i(0x67, 0, 0, 3, 0)]);
            r.ram[0x5000 / 8] = i(0x67, 0, 0, 4, 0).into();
            r.x[3] = alias;
            r.x[4] = PC;
            r.sys.sie = 32;
            r.sys.sstatus = 2;
            r.sys.deadline = 16;
            let mut m = machine(&r, backend, cache, 16);
            for _ in 0..16 {
                r.step().unwrap();
            }
            assert_eq!(m.execute(BLOCK_WORDS).unwrap(), Stop::Budget);
            compare(&mut m, &r, backend);
            assert_eq!(m.ctx().exec.left, 0);
            if cache == Cache::Reuse {
                assert_eq!((m.translations, m.returns), (2, 3));
                assert_eq!((m.ctx().reuse.probes, m.ctx().reuse.hits), (16, 14));
            } else {
                assert_eq!((m.translations, m.returns), (16, 17));
                assert_eq!(m.ctx().reuse, ReuseCounts::default());
            }
            m.ctx().exec.left = 1;
            m.vm.resume().unwrap();
            assert_eq!(m.execute(BLOCK_WORDS).unwrap(), r.step().unwrap_err());
            assert_eq!(m.ctx().exec.left, 1);
            compare(&mut m, &r, backend);
        }
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn high_pc_rechecks_new_physical_bytes_accessed_bit_and_privilege() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let pc = HIGH_HALF + 0x1000;
    let old = 0x1400_2373; // csrr x6,sscratch
    let new = 0x1400_23f3; // csrr x7,sscratch
    for backend in Backend::ALL {
        for (switch, flags, word, expected) in [
            (SATP, RWX, old, Stop::Budget),
            (SATP, RWX, new, Stop::Budget),
            (SATP, V | R, old, Trap(12, pc + 4)),
            (0x1020_0073, RWX, old, Trap(12, pc + 4)), // SRET to supervisor-only code
        ] {
            let mut r = initial(&[switch, old]);
            r.pc = pc;
            r.sys.sepc = pc + 4;
            r.sys.satp = MODE | (ROOT >> 12);
            r.sys.sscratch = 42;
            r.x[3] = MODE | ((ROOT + 4096) >> 12);
            r.ram[0x2000 / 8 + 256] = (BASE >> 2) | RWX;
            // Remap the same high address to the second 2 MiB of RAM.
            r.ram[0x3000 / 8 + 256] = ((BASE + 0x4000) >> 2) | V;
            r.ram[0x4000 / 8] = ((BASE + 0x20_0000) >> 2) | flags;
            r.ram[0x201000 / 8] = u64::from(word) << 32;
            let mut m = machine(&r, backend, Cache::Reuse, 2);
            m.prime(pc + 4).unwrap();
            m.prime(pc).unwrap();
            r.step().unwrap();
            assert_eq!(r.step().err().unwrap_or(Stop::Budget), expected);
            assert_eq!(m.execute(BLOCK_WORDS).unwrap(), expected);
            compare(&mut m, &r, backend);
            let counts = m.ctx().reuse;
            assert_eq!(counts.denied, u64::from(expected != Stop::Budget));
            assert_eq!(counts.changed, u64::from(word != old));
            assert_eq!(
                counts.hits,
                u64::from(expected == Stop::Budget && word == old)
            );
            assert_eq!(m.returns, 1 + usize::from(word != old));
            assert_eq!(m.ctx().exec.left, 0);
            assert_eq!(r.ram[0x4000 / 8] & A != 0, expected == Stop::Budget);
        }
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn bare_and_sv39_have_distinct_address_checks_at_the_same_pc() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    for backend in Backend::ALL {
        let mut r = initial(&[SATP, i(3, 3, 5, 4, 0), END]);
        r.x[3] = MODE | (ROOT >> 12);
        r.x[4] = WINDOW; // noncanonical Sv39 VA, would be a Bare access fault
        r.ram[0x2000 / 8 + 2] = (BASE >> 2) | RWX;
        let mut m = machine(&r, backend, Cache::Reuse, 2);
        m.prime(PC + 4).unwrap();
        r.step().unwrap();
        assert_eq!(r.step(), Err(Trap(13, WINDOW)));
        assert_eq!(m.execute(BLOCK_WORDS).unwrap(), Trap(13, WINDOW));
        compare(&mut m, &r, backend);
        assert_eq!(m.ctx().reuse.hits, 0);
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn fences_detect_a_changed_final_halfword_and_ignore_the_following_code() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    for backend in Backend::ALL {
        for fence in [FENCE_I, SFENCE] {
            for changed in [true, false] {
                // Patch either the last C.J or the next halfword to C.EBREAK.
                // The mixed block consists of C.NOP, ADDI x9,x0,42 and C.J.
                let mut r = initial(&[store(1, 3, 4), fence, 0x0493_0001, 0xa001_02a0, 1]);
                r.x[3] = PC + if changed { 14 } else { 16 };
                r.x[4] = 0x9002;
                let run = |cache| {
                    let mut m = machine(&r, backend, cache, 2);
                    m.prime(PC + 8).unwrap();
                    m.prime(PC).unwrap();
                    let expected = if changed {
                        Trap(3, PC + 14)
                    } else {
                        Stop::Budget
                    };
                    assert_eq!(m.execute(BLOCK_WORDS).unwrap(), expected);
                    assert_eq!(m.ctx().x[9], 42);
                    assert_eq!(m.ctx().sys.time, 2);
                    m
                };
                // Retain only the reference state while creating the next partition.
                let (sys, x, ram) = {
                    let mut classic = run(Cache::Classic);
                    (
                        classic.ctx().sys,
                        classic.ctx().x,
                        classic.vm.ram().to_vec(),
                    )
                };
                let mut reuse = run(Cache::Reuse);
                assert_eq!(sys, reuse.ctx().sys);
                assert_eq!(x, reuse.ctx().x);
                assert!(ram == reuse.vm.ram());
                assert_eq!(reuse.ctx().reuse.hits, u64::from(!changed));
                assert_eq!(reuse.ctx().reuse.changed, u64::from(changed));
                assert_eq!(reuse.returns, 1 + usize::from(changed));
            }
        }
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn remote_fence_hits_and_delivers_one_mmio_request_on_the_last_block() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    for backend in Backend::ALL {
        for fid in 0..=2 {
            let mut r = initial(&[0x73, i(3, 4, 5, 3, 0), END]);
            r.x[3] = sv39::UART_BASE + 5;
            r.x[10] = 1;
            r.x[16] = fid;
            r.x[17] = sv39::RFENCE;
            let mut m = machine(&r, backend, Cache::Reuse, 2);
            m.prime(PC + 4).unwrap();
            m.prime(PC).unwrap();
            assert_eq!(r.step(), Err(Stop::Sbi));
            assert_eq!(m.execute(BLOCK_WORDS).unwrap(), Stop::Sbi);
            compare(&mut m, &r, backend);
            m.vm.resume().unwrap();
            assert_eq!(r.step(), Err(Stop::Mmio));
            assert_eq!(m.execute(BLOCK_WORDS).unwrap(), Stop::Mmio);
            assert_eq!(r.mmio, Some((m.ctx().mmio_pa.into(), 1, false)));
            assert_eq!(m.ctx().reuse.hits, 1);
            assert_eq!((m.returns, m.translations, m.ctx().exec.left), (2, 2, 0));
            compare(&mut m, &r, backend);
        }
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn compressed_candidate_becomes_a_split_fetch_or_a_precise_suffix_fault() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let split = PC + 4094;
    for backend in Backend::ALL {
        for mapped in [true, false] {
            let mut r = initial(&[]);
            r.pc = split - 4;
            r.sys.satp = MODE | (ROOT >> 12);
            r.ram[0x2000 / 8 + 2] = ((BASE + 0x3000) >> 2) | V;
            r.ram[0x3000 / 8] = ((BASE + 0x4000) >> 2) | V;
            r.ram[0x4000 / 8 + 1] = (PC >> 2) | RWX;
            if mapped {
                r.ram[0x4000 / 8 + 2] = ((BASE + 0x6000) >> 2) | V | X;
            }
            r.ram[0x6000 / 8] = 0x02a0;
            // Publish a compressed jump, then change the first half to
            // an ADDI whose suffix is on a noncontiguous physical page.
            r.ram[0x1ff8 / 8] = (0xa001 << 48) | (u64::from(FENCE_I) << 16);
            let mut m = machine(&r, backend, Cache::Reuse, 2);
            m.prime(split).unwrap();
            m.prime(split - 4).unwrap();
            let entries = m.vm.cache.occupancy().entries;
            for ram in [object::pod::bytes_of_slice_mut(&mut r.ram), m.vm.ram()] {
                ram[0x1ffe..0x2000].copy_from_slice(&0x0513u16.to_le_bytes());
            }
            r.step().unwrap();
            let expected = if mapped {
                Stop::Budget
            } else {
                Trap(12, split + 2)
            };
            assert_eq!(r.step().err().unwrap_or(Stop::Budget), expected);
            assert_eq!(m.execute(BLOCK_WORDS).unwrap(), expected);
            compare(&mut m, &r, backend);
            assert_eq!(m.ctx().reuse.hits, 0);
            assert_eq!(m.ctx().reuse.changed, u64::from(mapped));
            assert_eq!(m.ctx().reuse.denied, u64::from(!mapped));
            assert_eq!(m.vm.cache.occupancy().entries, entries);
            assert_eq!(m.returns, 1 + usize::from(mapped));
        }
    }
}
