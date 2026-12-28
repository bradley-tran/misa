use super::*;
use crate::{arm::reference::Expected, elf::ARM_GUARD, machine::WHP};

const CHECKSUM: &[u8] = include_bytes!("../../../tests/fixtures/arm-checksum.elf");
const SVC: u32 = 0xef00_0000;

fn code(image: &mut ArmImage, at: usize, words: &[u32]) {
    for (index, word) in words.iter().enumerate() {
        let pos = at + index * 4;
        image.permissions[pos / PAGE] = FLAT_R | FLAT_X;
        image.ram[pos..pos + 4].copy_from_slice(&word.to_le_bytes());
    }
}

fn program(words: &[u32]) -> ArmImage {
    let mut image = ArmImage {
        entry: 0x1000,
        ram: vec![0; RAM_SIZE],
        permissions: [0; FLAT_PAGES],
    };
    image.permissions[2] = FLAT_R | FLAT_W;
    image.permissions[FLAT_PAGES - 16..].fill(FLAT_R | FLAT_W);
    code(&mut image, 0x1000, words);
    image
}

#[test]
fn backend_selection() {
    assert_eq!(backends(&Backend::ALL).unwrap(), BACKENDS);
    for b in Backend::ALL {
        assert_eq!(backends(&[b]).is_ok(), BACKENDS.contains(&b));
    }
}

#[test]
fn rust_checksum_in_interpreter() {
    let image = ArmImage::load(CHECKSUM).unwrap();
    let mut e = Expected::from_image(&image);
    assert_eq!(e.cpu.r[13], ARM_SP);
    let stop = (0..BLOCK_LIMIT).find_map(|_| e.step(&image.permissions));
    assert_eq!(stop, Some(Stop::Result(0x6b5a_d6ad)));
    assert_eq!(e.cpu.r[13], ARM_SP);
    assert_eq!(e.cpu.r[14], 0x10018);
    assert_eq!(&e.ram[0x12100..0x12104], &0x6b5a_d6adu32.to_le_bytes());
}

fn compare(vm: &mut FlatVm, expected: &Expected, pc: u32) {
    assert_eq!(*state(vm), expected.cpu, "registers at {pc:#010x}");
    assert_eq!(vm.context().key, u64::from(expected.pc), "PC at {pc:#010x}");
    if vm.ram() != expected.ram {
        let i = vm
            .ram()
            .iter()
            .zip(&expected.ram)
            .position(|(a, b)| a != b)
            .unwrap();
        panic!("RAM differs at {i:#010x} after {pc:#010x}");
    }
}

// Replay each program in a fresh partition with one-instruction blocks,
// then with the ordinary cache. Compare even after a skipped or trapped op.
fn check(image: &ArmImage, initial: &[(usize, u32)], want: Stop) -> Expected {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let mut last = None;
    for backend in BACKENDS {
        for variant in [VARIANTS[1], VARIANTS[4]] {
            let mut e = Expected::from_image(image);
            for &(index, value) in initial {
                e.cpu.r[index] = value;
            }
            let mut stepper = Machine::new(image, backend, variant.plan()).unwrap();
            for &(index, value) in initial {
                state(&mut stepper.vm).r[index] = value;
            }
            let mut stop = None;
            for _ in 0..BLOCK_LIMIT {
                let pc = e.pc;
                stop = e.step(&image.permissions);
                let got = stepper.step().unwrap();
                assert_eq!(got, stop, "{backend:?} {} at {pc:#010x}", variant.name);
                compare(&mut stepper.vm, &e, pc);
                if stop.is_some() {
                    break;
                }
            }
            assert_eq!(stop, Some(want));
            drop(stepper);
            let mut cached = Machine::new(image, backend, variant.plan()).unwrap();
            for &(index, value) in initial {
                state(&mut cached.vm).r[index] = value;
            }
            assert_eq!(cached.execute(BLOCK_WORDS).unwrap(), want);
            compare(&mut cached.vm, &e, e.pc);
            if want == Stop::Result(0x6b5a_d6ad) {
                assert!(cached.translations < 10);
                assert!(BLOCK_LIMIT - cached.vm.context().left > 256);
            }
            last = Some(e);
        }
    }
    last.unwrap()
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn rust_checksum_lockstep_and_cached() {
    check(
        &ArmImage::load(CHECKSUM).unwrap(),
        &[],
        Stop::Result(0x6b5a_d6ad),
    );
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn data_permissions_alignment_and_writeback() {
    // Read the code first to exercise a present but read-only shadow PTE.
    let e = check(
        &program(&[0xe591_0000, 0xe481_0004]),
        &[(1, 0x1000)],
        Stop::Write(0x1000),
    );
    assert_eq!((e.pc, e.cpu.r[1]), (0x1004, 0x1000));
    let mut execute_only = program(&[0xe59f_0000]);
    execute_only.permissions[1] = FLAT_X;
    check(&execute_only, &[], Stop::Read(0x1008));
    let sp = ARM_GUARD + PAGE as u32;
    let e = check(
        &program(&[0xe287_7001, 0xe52d_7004]),
        &[(13, sp)],
        Stop::Write(sp - 4),
    );
    assert_eq!((e.cpu.r[7], e.cpu.r[13]), (1, sp));
    let e = check(
        &program(&[0xe491_5004]),
        &[(1, 0x2001), (5, 42)],
        Stop::Alignment(0x2001),
    );
    assert_eq!((e.cpu.r[1], e.cpu.r[5]), (0x2001, 42));
    check(
        &program(&[0xe5d1_0000]),
        &[(1, u32::MAX)],
        Stop::Read(u32::MAX),
    );
    check(
        &program(&[0xe581_0000]),
        &[(1, 0x3000)],
        Stop::Write(0x3000),
    );
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn bytes_indexing_and_skipped_transfers() {
    let image = program(&[
        0x0492_5004, // LDREQ r5,[r2],#4 skipped with unmapped r2
        0x05a1_5004, // STREQ r5,[r1,#4]! skipped on writable page
        0xe5e1_5001, // STRB r5,[r1,#1]!
        0xe4d1_0001, // LDRB r0,[r1],#1
        0xe701_5003, // STR r5,[r1,-r3]
        0xe711_6003, // LDR r6,[r1,-r3]
        0xe54d_0001, // STRB r0,[sp,#-1]
        SVC,
    ]);
    let e = check(
        &image,
        &[(1, 0x2004), (3, 6), (5, 0x1234_abcd), (7, RESULT_CALL)],
        Stop::Result(0xcd),
    );
    assert_eq!(
        (e.cpu.r[1], e.cpu.r[2], e.cpu.r[6]),
        (0x2006, 0, 0x1234_abcd)
    );
    assert_eq!(e.ram[RAM_SIZE - 1], 0xcd);
    assert_eq!(&e.ram[0x2008..0x200c], &[0; 4]);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn predicates_flags_and_shifter_carry() {
    let mut words = Vec::new();
    for compare in [0xe350_0000, 0xe351_0001, 0xe352_0001, 0xe353_0001] {
        words.push(compare); // zero, borrow, signed overflow, positive
        for cond in 0..15 {
            words.push((cond << 28) | 0x0284_4001); // ADD{cond} r4,r4,#1
        }
    }
    words.extend([
        0xe092_5002, // ADDS r5,r2,r2: carry and overflow
        0xe1b0_5022, // MOVS r5,r2,LSR #32
        0xe1b0_5042, // MOVS r5,r2,ASR #32
        0xe1b0_5063, // MOVS r5,r3,RRX
        0xe1b0_50e3, // MOVS r5,r3,ROR #1
        0xe1b0_5082, // MOVS r5,r2,LSL #1
        0xe3b0_5102, // MOVS r5,#0x80000000
        0xe315_0001, // TST r5,#1 preserves C,V
        0xe1a0_0004,
        SVC,
    ]);
    let e = check(
        &program(&words),
        &[(2, 0x8000_0000), (3, 3), (7, RESULT_CALL)],
        Stop::Result(32),
    );
    assert_eq!((e.cpu.n, e.cpu.z, e.cpu.c, e.cpu.v), (0, 1, 1, 1));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn logical_operations_and_negative_literal_offsets() {
    let image = program(&[
        0xea00_0000, // B over the literal
        0x1122_3344,
        0xe51f_000c, // LDR r0,[pc,#-12]
        0xe3e0_10ff, // MVN r1,#255
        0xe010_0001, // ANDS r0,r0,r1
        0xe390_0055, // ORRS r0,r0,#0x55
        0xe3d0_0005, // BICS r0,r0,#5
        0xe230_000f, // EORS r0,r0,#15
        0xe310_0c01, // TST r0,#256
        SVC,
    ]);
    let e = check(&image, &[(7, RESULT_CALL)], Stop::Result(0x1122_335f));
    assert_eq!((e.cpu.n, e.cpu.z, e.cpu.c, e.cpu.v), (0, 0, 0, 0));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn precise_stops_and_page_boundaries() {
    let e = check(
        &program(&[0xe280_0001, 0xffff_ffff]),
        &[],
        Stop::Instruction(u32::MAX),
    );
    assert_eq!((e.pc, e.cpu.r[0]), (0x1004, 1));
    check(
        &program(&[0x0fff_ffff, 0xef00_0001]),
        &[(7, RESULT_CALL)],
        Stop::Svc(1),
    );
    check(&program(&[SVC]), &[], Stop::Svc(0));
    check(&program(&[STOP]), &[], Stop::Instruction(STOP));
    for target in [0x1001, 0x1002] {
        check(
            &program(&[0xe12f_ff10]),
            &[(0, target)],
            Stop::Target(target),
        );
    }
    let mut image = program(&[]);
    image.entry = 0x1ffc;
    code(&mut image, 0x1ffc, &[0xe280_0001]);
    let e = check(&image, &[], Stop::Fetch);
    assert_eq!((e.pc, e.cpu.r[0]), (0x2000, 1));
    code(&mut image, 0x2000, &[SVC]);
    check(&image, &[(7, RESULT_CALL)], Stop::Result(1));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn collisions_and_misses_do_not_reset_budget() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let mut image = program(&[0xea00_0ffe]); // B 0x5000
    code(&mut image, 0x5000, &[0xeaff_effe]); // B 0x1000, same direct-mapped slot
    for backend in BACKENDS {
        let mut m = Machine::new(&image, backend, VARIANTS[4].plan()).unwrap();
        m.vm.context().left = 7;
        assert_eq!(m.execute(BLOCK_WORDS).unwrap(), Stop::Budget);
        assert_eq!(m.translations, 7);
        assert_eq!(m.vm.context().key, 0x5000);
        assert_eq!(m.vm.context().left, 0);
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn cache_eviction_preserves_stubs_bindings_and_data_mappings() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    // Enough LDRs to fill even the smaller shadow blocks' 1 MiB arena.
    let mut words = vec![0xe591_0000; 512 * BLOCK_WORDS];
    words.push(SVC);
    let mut image = program(&words);
    image.ram[RAM_SIZE - 4..].copy_from_slice(&42u32.to_le_bytes());
    for backend in BACKENDS {
        let mut m = Machine::new(&image, backend, VARIANTS[4].plan()).unwrap();
        let r = &mut state(&mut m.vm).r;
        r[1] = ARM_SP - 4;
        r[7] = RESULT_CALL;
        assert_eq!(m.execute(BLOCK_WORDS).unwrap(), Stop::Result(42));
        assert_eq!(m.translations, 513);
        assert!(m.vm.flushes > 0);
        assert_eq!(m.vm.context().refills, 1);
        assert_eq!(m.vm.context().left, BLOCK_LIMIT - 513);
    }
}
