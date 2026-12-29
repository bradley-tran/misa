use super::*;
use crate::machine::WHP;

#[test]
fn selection_combines_reads_and_writes_and_breaks_ties_by_register() {
    let mut e = Expected::default();
    e.reads[14] = 8;
    e.reads[11] = 5;
    e.writes[11] = 4;
    e.writes[6] = 8;
    let ranking = rank(&e);
    assert_eq!(&ranking[..8], &[11, 6, 14, 0, 1, 2, 3, 4]);
    for ((v, size), saves) in guided(&ranking).into_iter().zip([4, 6, 8]).zip([0, 1, 3]) {
        assert_eq!(v.pinned, &ranking[..size]);
        assert_eq!(v.plan().volatile_count(), saves);
        assert_eq!(v.unpinned(&e.reads), 0);
        assert_eq!(v.unpinned(&e.writes), 0);
    }
    assert_eq!(VARIANTS[4].unpinned(&e.reads), 13);
    assert_eq!(VARIANTS[4].unpinned(&e.writes), 4);
}

#[test]
fn compiled_training_and_evaluation_are_disjoint_and_reproducible() {
    let (order, csv) = train().unwrap();
    assert_eq!(order, [7, 5, 6, 4, 1, 0, 3, 12, 14, 2, 13, 11, 8, 9, 10]);
    assert_eq!(csv.lines().count(), 16);
    for (name, bytes, result) in ELFS {
        assert_ne!(bytes, TRAIN);
        let w = Workload::elf(name, bytes, result).unwrap();
        let e = w.expected;
        assert_eq!(e.cpu.r[13], crate::elf::ARM_SP);
        assert_eq!(e.blocks, ELF_ITERS + 3);
        if name == "arm-reg-stride" {
            assert_eq!(e.refills(Backend::Shadow), [515, 0]);
            assert_eq!(e.refills(Backend::Tlb256), [32772, 32771]);
        } else {
            for backend in BACKENDS {
                assert_eq!(e.refills(backend), [3, 0]);
            }
        }
    }
    assert_eq!(train().unwrap(), (order, csv));
}

#[test]
fn paired_rule_requires_both_controls_in_every_warm_elf_case() {
    let (name, bytes, result) = ELFS[0];
    let w = Workload::elf(name, bytes, result).unwrap();
    let (ranking, _) = train().unwrap();
    let variants = guided(&ranking);
    let plans = [&VARIANTS[1..], &variants].concat();
    let mut report = Report::new();
    let sample = |ns| Trial {
        ns: [1000 - ns, ns],
        bytes: 100,
        translation_ns: 0,
        spills: [0; 2],
        pretranslated: 0,
        translations: [5, 0],
        returns: [6, 1],
    };
    // A tie to either control disqualifies a plan. Slower cold runs do not.
    let mut samples = [100, 90, 80, 110, 85, 80, 100].map(|n| vec![sample(n)]);
    report.summarize(&w, Backend::Shadow, &plans, &samples);
    assert_eq!(report.qualifies, [true, false, false]);
    // Paired differences [-5, -5, 5] have a negative median but Q3 = 0.
    samples = [100, 90, 80, 110, 85, 70, 75].map(|n| vec![sample(n), sample(n), sample(n)]);
    samples[4][2] = sample(95);
    report.summarize(&w, Backend::Tlb256, &plans, &samples);
    assert_eq!(report.qualifies, [false; 3]);
    for row in report.summary.lines() {
        assert_eq!(row.split(',').count(), 19);
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn guided_elf_restarts_retain_code_and_data_mappings() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let (ranking, _) = train().unwrap();
    for bytes in [TRAIN, ELFS[0].1, ELFS[1].1] {
        let image = ArmImage::load(bytes).unwrap();
        let e = reference::run_image(&image).unwrap();
        for backend in BACKENDS {
            let refills = e.refills(backend);
            for v in guided(&ranking) {
                let t = elf_trial(&image, &e, v, backend, refills).unwrap();
                assert_eq!(t.translations, [5, 0]);
                assert_eq!(t.returns, [6, 1]);
                assert_eq!(
                    t.spills,
                    refills.map(|n| n as usize * v.plan().volatile_count())
                );
            }
        }
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn guided_bindings_survive_budget_miss_reentry_and_faults() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let (ranking, _) = train().unwrap();
    for backend in BACKENDS {
        for v in guided(&ranking) {
            let plan = v.plan();
            // All plans pin r7 and r5. Change r5 on the host between entries.
            let code = translate(&[0xe087_7005; 2], &plan, backend, 1).unwrap();
            let mut vm = FlatVm::new(backend, &plan, &code).unwrap();
            state(&mut vm).r[5] = 7;
            vm.prepare(BASE.into(), 1).unwrap();
            assert_eq!(vm.run().unwrap(), BUDGET);
            assert_eq!(state(&mut vm).r[7], 7);
            state(&mut vm).r[5] = 35;
            vm.prepare((BASE + 4).into(), 2).unwrap();
            assert_eq!(vm.run().unwrap(), TRANSLATE);
            assert_eq!(vm.context().key, u64::from(BASE + 8));
            assert_eq!(state(&mut vm).r[7], 42);
            drop(vm);

            let mut trace = traces::make("guard", 2);
            trace.input.r[5] = RAM_SIZE as u32;
            // Update r7, then fault on LDR r6,[r5],#4 without writeback.
            trace.words = vec![0xe087_7006, 0xe495_6004, STOP];
            let e = reference::run(&trace, BLOCK_WORDS);
            assert_eq!(e.port, TRAP);
            let code = translate(&trace.words, &plan, backend, BLOCK_WORDS).unwrap();
            let mut vm = FlatVm::new(backend, &plan, &code).unwrap();
            *state(&mut vm) = trace.input;
            vm.ram().copy_from_slice(&trace.ram);
            vm.prepare(BASE.into(), e.blocks).unwrap();
            let port = vm.run().unwrap();
            e.verify(&mut vm, port).unwrap();
        }
    }
}
