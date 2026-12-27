use super::*;

#[test]
fn carry_guard_skips_invalid_load_and_preserves_last_value() {
    let e = reference::run(&traces::make("guard", 4), BLOCK_WORDS);
    assert_eq!(e.port, BREAK);
    assert_eq!(e.cpu.r[..4], [6, RAM_SIZE as u32, u32::MAX, 3]);
    assert_eq!((e.cpu.n, e.cpu.z, e.cpu.c, e.cpu.v), (1, 0, 0, 0));
    assert_eq!(e.refills(Backend::Shadow), [1, 0]);
    assert_eq!(e.instructions, 16);
    assert_eq!(e.blocks, 5);
    let empty = traces::make("guard", 1);
    let e = reference::run(&empty, BLOCK_WORDS);
    assert_eq!(e.cpu.r[3], empty.input.r[3]);
    assert_eq!(e.refills(Backend::Tlb256), [0, 0]);
}

#[test]
fn traces_decode_and_model_expected_traffic() {
    for name in traces::NAMES {
        let trace = traces::make(name, 1024);
        let e = reference::run(&trace, BLOCK_WORDS);
        assert_eq!(e.port, BREAK);
        assert_eq!(e.blocks, if name == "empty" { 1 } else { 1025 });
        for backend in measure::BACKENDS {
            for variant in VARIANTS {
                let blocks =
                    translate(&trace.words, &variant.plan(), backend, BLOCK_WORDS).unwrap();
                assert_eq!(blocks.len(), if name == "empty" { 1 } else { 2 });
            }
        }
        if name == "shuffled" {
            assert_eq!(e.refills(Backend::Shadow), [512, 0]);
            assert_eq!(e.refills(Backend::Tlb256), [1024, 1024]);
        }
    }
    for word in [0xffff_ffff, 0xe08f_0001, 0xe491_1004, 0xe59f_0000] {
        assert!(translate(&[word], &VARIANTS[0].plan(), Backend::Shadow, 1).is_err());
    }
}

fn compare(trace: &traces::Trace, limit: usize) {
    let expected = reference::run(trace, limit);
    for backend in measure::BACKENDS {
        for variant in VARIANTS {
            let plan = variant.plan();
            let code = translate(&trace.words, &plan, backend, limit).unwrap();
            let mut vm = FlatVm::new(backend, &plan, &code).unwrap();
            *state(&mut vm) = trace.input;
            vm.ram().copy_from_slice(&trace.ram);
            vm.prepare(BASE.into(), expected.blocks).unwrap();
            let port = vm.run().unwrap();
            expected
                .verify(&mut vm, port)
                .unwrap_or_else(|e| panic!("{} {backend:?} {}: {e}", trace.name, variant.name));
            assert_eq!(vm.context().refills, expected.refills(backend)[0]);
        }
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn mappings_agree_across_dispatch_and_refills() {
    let _guard = crate::machine::WHP
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for name in traces::NAMES {
        let trace = traces::make(name, 1025);
        for limit in [1, BLOCK_WORDS] {
            compare(&trace, limit);
        }
    }
    compare(&traces::make("guard", 1), BLOCK_WORDS);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn fault_preserves_prior_updates_and_suppresses_writeback() {
    let _guard = crate::machine::WHP
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut trace = traces::make("guard", 2);
    trace.input.r[4] = 0x8000_0000;
    for (access, addr) in [
        (0xe491_7004, RAM_SIZE as u32),
        (0xe481_7004, 0xffff_fffc),
        (0xe491_7004, 3),
    ] {
        trace.input.r[1] = addr;
        // Change R13D and R11D under fixed8 before faulting. SUBS overflows.
        trace.words = vec![0xe087_7006, 0xe254_4001, access, STOP];
        let e = reference::run(&trace, BLOCK_WORDS);
        assert_eq!(e.port, TRAP);
        assert_eq!(e.pc, BASE + 8);
        assert_eq!(e.cpu.r[1], addr);
        assert_eq!(e.cpu.v, 1);
        compare(&trace, BLOCK_WORDS);
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn budget_and_miss_publish_state_and_reentry_reloads_it() {
    let _guard = crate::machine::WHP
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let plan = VARIANTS[4].plan();
    let blocks = translate(&[0xe087_7001, 0xe087_7001], &plan, Backend::Shadow, 1).unwrap();
    let mut vm = FlatVm::new(Backend::Shadow, &plan, &blocks).unwrap();
    state(&mut vm).r[1] = 7;
    vm.prepare(BASE.into(), 1).unwrap();
    assert_eq!(vm.run().unwrap(), BUDGET);
    assert_eq!(vm.context().key, u64::from(BASE + 4));
    assert_eq!(state(&mut vm).r[7], 7);
    state(&mut vm).r[1] = 35;
    vm.prepare((BASE + 4).into(), 2).unwrap();
    assert_eq!(vm.run().unwrap(), TRANSLATE);
    assert_eq!(vm.context().key, u64::from(BASE + 8));
    assert_eq!(vm.context().left, 1);
    assert_eq!(state(&mut vm).r[7], 42);
}
