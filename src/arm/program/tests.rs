use super::*;
use crate::{arm::reference::Expected, elf::ARM_GUARD, machine::WHP};

mod dsp;
mod integer;
mod multiple;
mod supervisor;

const CHECKSUM: &[u8] = include_bytes!("../../../tests/fixtures/arm-checksum.elf");
const MIXED: [&[u8]; 2] = [
    include_bytes!("../../../tests/fixtures/arm-mixed-arm.elf"),
    include_bytes!("../../../tests/fixtures/arm-mixed-thumb.elf"),
];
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

fn halves(image: &mut ArmImage, at: usize, instructions: &[u16]) {
    for (i, h) in instructions.iter().enumerate() {
        let pos = at + i * 2;
        image.permissions[pos / PAGE] = FLAT_R | FLAT_X;
        image.ram[pos..pos + 2].copy_from_slice(&h.to_le_bytes());
    }
}

fn thumb(instructions: &[u16]) -> ArmImage {
    let mut image = program(&[]);
    image.entry |= 1;
    halves(&mut image, 0x1000, instructions);
    image
}

// Run the same golden cases on hosts with and without WHP.
type Runner = fn(&ArmImage, &[(usize, u32)], Stop) -> Expected;

fn interpret(image: &ArmImage, initial: &[(usize, u32)], want: Stop) -> Expected {
    let mut e = Expected::from_image(image);
    for &(index, value) in initial {
        e.cpu.r[index] = value;
    }
    let stop = (0..BLOCK_LIMIT).find_map(|_| e.step(&image.permissions));
    assert_eq!(stop, Some(want), "at {:#010x}", e.pc);
    e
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

#[test]
fn mixed_entries_in_interpreter() {
    for (bytes, entry) in MIXED.into_iter().zip([0x10000, 0x11001]) {
        let image = ArmImage::load(bytes).unwrap();
        assert_eq!(image.entry, entry);
        let mut e = Expected::from_image(&image);
        let stop = (0..100).find_map(|_| e.step(&image.permissions));
        assert_eq!(stop, Some(Stop::Result(42)));
        assert_eq!((e.cpu.r[4], e.cpu.r[13]), (7, ARM_SP));
        assert_eq!(e.thumb, entry & 1 != 0);
    }
}

fn compare(vm: &mut FlatVm, expected: &Expected, pc: u32) {
    assert_eq!(*state(vm), expected.cpu, "registers at {pc:#010x}");
    let key = vm.context().key;
    assert_eq!(key & !1, u64::from(expected.pc), "PC at {pc:#010x}");
    assert_eq!(
        key & 1 != 0,
        expected.thumb,
        "instruction set at {pc:#010x}"
    );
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
fn mixed_entries_lockstep_and_cached() {
    for bytes in MIXED {
        let image = ArmImage::load(bytes).unwrap();
        let e = check(&image, &[], Stop::Result(42));
        assert_eq!((e.cpu.r[4], e.cpu.r[13]), (7, ARM_SP));
        assert_eq!(e.thumb, image.entry & 1 != 0);
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn one_address_two_instruction_sets() {
    // ARM MOV r2,#42 is also Thumb MOVS r0,#42 followed by B 0x1746.
    // BX revisits exactly the same bytes with a different dispatch tag.
    let mut image = program(&[0xe3a0_202a, 0xe12f_ff11]);
    halves(&mut image, 0x1746, &[0xdf00]);
    let e = check(&image, &[(1, 0x1001), (7, RESULT_CALL)], Stop::Result(42));
    assert_eq!((e.pc, e.thumb, e.cpu.r[2]), (0x1746, true, 42));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn calls_preserve_the_callers_mode_and_read_lr_before_linking() {
    // BLX immediate with H=1. BX LR must return to ARM at 0x1004.
    let mut image = program(&[0xfb00_0000, SVC]);
    halves(&mut image, 0x100a, &[0x202a, 0x4770]);
    let e = check(&image, &[(7, RESULT_CALL)], Stop::Result(42));
    assert_eq!((e.pc, e.thumb, e.cpu.r[14]), (0x1004, false, 0x1004));

    // BLX LR (ARM), BLX LR (Thumb), BX LR (ARM), then Thumb SVC.
    let mut image = program(&[0xe12f_ff3e, 0xe12f_ff1e]);
    halves(&mut image, 0x100a, &[0x47f0, 0x202a, 0xdf00]);
    let e = check(&image, &[(7, RESULT_CALL), (14, 0x100b)], Stop::Result(42));
    assert_eq!((e.pc, e.thumb, e.cpu.r[14]), (0x100e, true, 0x100d));

    let e = check(
        &thumb(&[0x47b8]),
        &[(7, 0x1002), (14, 9)],
        Stop::Target(0x1002),
    );
    assert_eq!((e.pc, e.thumb, e.cpu.r[14]), (0x1000, true, 9));
    let e = check(&program(&[0xe12f_ff10]), &[(0, 0x3003)], Stop::Fetch);
    assert_eq!((e.pc, e.thumb), (0x3002, true));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn thumb_calls_split_across_pages_are_one_instruction() {
    let mut image = program(&[]);
    image.entry = 0x1ffd;
    halves(&mut image, 0x1ffc, &[0x2001, 0xf000]);
    // Suffix on a non-executable page. Even the prefix has no effect.
    image.ram[0x2000..0x2002].copy_from_slice(&0xf801u16.to_le_bytes());
    let e = check(&image, &[(14, 99)], Stop::Fetch);
    assert_eq!(
        (e.pc, e.thumb, e.cpu.r[0], e.cpu.r[14]),
        (0x1ffe, true, 1, 99)
    );
    halves(&mut image, 0x2000, &[0xf801, 0xdf00, 0x3029, 0x4770]); // BL to Thumb
    let e = check(&image, &[(7, RESULT_CALL)], Stop::Result(42));
    assert_eq!((e.pc, e.cpu.r[14]), (0x2002, 0x2003));
    halves(&mut image, 0x2000, &[0xe802]); // BLX to ARM, clear target bit 1
    code(&mut image, 0x2004, &[0xe280_0029, 0xe12f_ff1e]);
    let e = check(&image, &[(7, RESULT_CALL)], Stop::Result(42));
    assert_eq!((e.pc, e.cpu.r[14]), (0x2002, 0x2003));

    // Last halfword in all RAM, with no possible lookahead.
    image.entry = ARM_SP - 1;
    halves(&mut image, RAM_SIZE - 2, &[0xf000]);
    check(&image, &[], Stop::Fetch);
    halves(&mut image, RAM_SIZE - 2, &[0xdf00]);
    check(&image, &[(7, RESULT_CALL)], Stop::Result(0));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn predicated_stack_transfers_skip_all_side_effects() {
    let image = program(&[
        0x092d_40f0, // STMDBEQ sp!,{r4-r7,lr} would write to the stack
        0x08bd_80f0, // LDMIAEQ sp!,{r4-r7,pc} would fault above RAM
        0x012f_ff34, // BLXEQ r4 would fault on an invalid target
        SVC,
    ]);
    let e = check(
        &image,
        &[(4, 2), (7, RESULT_CALL), (14, 77)],
        Stop::Result(0),
    );
    assert_eq!((e.cpu.r[13], e.cpu.r[14]), (ARM_SP, 77));
    assert_eq!(e.ram, image.ram);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn stack_faults_commit_only_completed_words() {
    let guard = ARM_GUARD as usize;
    for mut image in [program(&[0xe92d_40a0]), thumb(&[0xb5a0])] {
        image.permissions[guard / PAGE - 1] = FLAT_R | FLAT_W;
        let sp = ARM_GUARD + 4;
        let e = check(
            &image,
            &[(5, 11), (7, 22), (13, sp), (14, 33)],
            Stop::Write(ARM_GUARD),
        );
        assert_eq!((e.pc, e.cpu.r[13]), (0x1000, sp));
        assert_eq!(
            &e.ram[guard - 8..guard + 4],
            &[11, 0, 0, 0, 22, 0, 0, 0, 0, 0, 0, 0]
        );
    }
    for mut image in [program(&[0xe8bd_80a0]), thumb(&[0xbda0])] {
        image.permissions[guard / PAGE - 1] = FLAT_R | FLAT_W;
        image.ram[guard - 8] = 11;
        image.ram[guard - 4] = 22;
        let sp = ARM_GUARD - 8;
        let e = check(&image, &[(13, sp)], Stop::Read(ARM_GUARD));
        assert_eq!(
            (e.pc, e.cpu.r[5], e.cpu.r[7], e.cpu.r[13]),
            (0x1000, 11, 22, sp)
        );
        image.ram[0x2000] = 42;
        image.ram[0x2008] = 2;
        let e = check(&image, &[(13, 0x2000)], Stop::Target(2));
        assert_eq!((e.pc, e.cpu.r[5], e.cpu.r[13]), (0x1000, 42, 0x2000));
    }
    let e = check(&thumb(&[0xb403]), &[(13, 0x2009)], Stop::Alignment(0x2001));
    assert_eq!(e.cpu.r[13], 0x2009);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn thumb_arithmetic_high_registers_and_flags() {
    let image = thumb(&[
        0x1c48, // ADDS r0,r1,#1: signed overflow
        0x0002, // MOVS r2,r0 preserves C and V
        0x1a53, // SUBS r3,r2,r1: no borrow, signed overflow
        0x4698, // MOV r8,r3
        0x4644, // MOV r4,r8
        0x4444, // ADD r4,r8
        0x4544, // CMP r4,r8
        0x1e65, // SUBS r5,r4,#1
        0x42ab, // CMP r3,r5
        0xd100, // BNE not taken
        0xe000, // B over MOVS
        0x2500, 0x2029, // MOVS r0,#41
        0x1828, // ADDS r0,r5,r0
        0xdf00,
    ]);
    let e = check(
        &image,
        &[(1, 0x7fff_ffff), (7, RESULT_CALL)],
        Stop::Result(42),
    );
    assert_eq!(e.cpu.r[2..6], [0x8000_0000, 1, 2, 1]);
    assert_eq!((e.cpu.n, e.cpu.z, e.cpu.c, e.cpu.v), (0, 0, 0, 0));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn thumb_data_offsets_and_stack_locals() {
    let image = thumb(&[
        0x508b, // STR r3,[r1,r2]
        0x684c, // LDR r4,[r1,#4]
        0x608c, // STR r4,[r1,#8]
        0x3204, 0x588d, // LDR r5,[r1,r2]
        0x730d, // STRB r5,[r1,#12]
        0x3204, 0x5c8e, // LDRB r6,[r1,r2]
        0x3201, 0x548e, // STRB r6,[r1,r2]
        0x7b48, // LDRB r0,[r1,#13]
        0xb082, // SUB sp,#8
        0xae01, // ADD r6,sp,#4
        0x9301, // STR r3,[sp,#4]
        0x9a01, // LDR r2,[sp,#4]
        0xb002, // ADD sp,#8
        0xb40c, // PUSH {r2,r3}
        0xbc30, // POP {r4,r5}
        0xdf00,
    ]);
    let value = 0xabcdef2a;
    let e = check(
        &image,
        &[(1, 0x2000), (2, 4), (3, value), (7, RESULT_CALL)],
        Stop::Result(42),
    );
    assert_eq!(e.cpu.r[2..6], [value; 4]);
    assert_eq!((e.cpu.r[6], e.cpu.r[13]), (ARM_SP - 4, ARM_SP));
    assert_eq!(&e.ram[0x200c..0x2010], &[42, 42, 0, 0]);

    let mut image = thumb(&[0x2601, 0x4801, 0xdf00, 0xde00, 42, 0]); // LDR at PC % 4 == 2
    check(&image, &[(7, RESULT_CALL)], Stop::Result(42));
    image.permissions[1] = FLAT_X;
    let e = check(&image, &[], Stop::Read(0x1008));
    assert_eq!((e.pc, e.thumb, e.cpu.r[6]), (0x1002, true, 1));
    check(&thumb(&[0x6808]), &[(1, 0x2002)], Stop::Alignment(0x2002));
    check(&thumb(&[0x7008]), &[(1, 0x1001)], Stop::Write(0x1001));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn invalid_calls_lists_and_thumb_service_calls() {
    for h in [
        0xb400, 0xbc00, 0xc000, 0xc800, 0xc103, 0x4781, 0x47f8, 0xde00, 0xe800, 0xf800,
    ] {
        check(&thumb(&[h]), &[], Stop::Instruction(h.into()));
    }
    for tail in [0xe801, 0x2000] {
        let e = check(
            &thumb(&[0xf000, tail]),
            &[(14, 99)],
            Stop::Instruction(0xf000_0000 | u32::from(tail)),
        );
        assert_eq!((e.pc, e.cpu.r[14]), (0x1000, 99));
    }
    for word in [
        0xe92d_0000,
        0xe92d_8000,
        0xe8bd_2000,
        0xe8bd_c000,
        0xe8b1_0003, // LDM with base in list and writeback
        0xe8a1_0003, // STM with writeback and another register before base
        0xe89f_0001, // PC base
        0xe8d1_0001, // user register bank
        0xe8f1_8000, // exception return
    ] {
        check(&program(&[word]), &[], Stop::Instruction(word));
    }
    check(&thumb(&[0xdf00]), &[], Stop::Svc(0));
    check(&thumb(&[0xdfff]), &[(7, RESULT_CALL)], Stop::Svc(255));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn thumb_block_limit_and_cached_budget() {
    let mut h = vec![0x3001; BLOCK_WORDS - 1];
    h.extend([0xf000, 0xf801, 0xdf00, 0x3001, 0x4770]); // BL as the last instruction
    check(
        &thumb(&h),
        &[(7, RESULT_CALL)],
        Stop::Result(BLOCK_WORDS as u32),
    );
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let image = thumb(&[0x2007, 0xe7fe]); // Same slot, different halfwords.
    for backend in BACKENDS {
        let mut m = Machine::new(&image, backend, VARIANTS[4].plan()).unwrap();
        m.vm.context().left = 7;
        assert_eq!(m.execute(BLOCK_WORDS).unwrap(), Stop::Budget);
        assert_eq!(
            (m.vm.context().key, m.vm.context().left, m.translations),
            (0x1003, 0, 2)
        );
    }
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
    check(
        &program(&[0xe12f_ff10]),
        &[(0, 0x1002)],
        Stop::Target(0x1002),
    );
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
        assert!(m.vm.cache.flushes > 0);
        assert_eq!(m.vm.context().refills, 1);
        assert_eq!(m.vm.context().left, BLOCK_LIMIT - 513);
    }
}
