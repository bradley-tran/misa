use super::*;

const DSP: &[u8] = include_bytes!("../../../../tests/fixtures/arm-dsp.elf");

fn example(run: Runner) {
    let image = ArmImage::load(DSP).unwrap();
    let e = run(&image, &[], Stop::Result(0x8000_002b));
    assert_eq!((e.cpu.r[13], e.cpu.q, e.thumb), (ARM_SP, 1, false));
    assert_eq!((e.cpu.r[6], e.cpu.r[8]), (0xfffc_0003, 0xfffa_0006));
    assert_eq!(&e.ram[RAM_SIZE - 16..RAM_SIZE - 8], &e.ram[RAM_SIZE - 8..]);
}

fn saturation(run: Runner) {
    let (min, max) = (i32::MIN, i32::MAX);
    for (instruction, lhs, rhs, result, q) in [
        (0xe102_0051, max - 1, 1, max, 0), // QADD r0,r1,r2
        (0xe102_0051, max, 1, max, 1),
        (0xe102_0051, min, -1, min, 1),
        (0xe122_0051, min, 1, min, 1), // QSUB
        (0xe122_0051, max, -1, max, 1),
        (0xe122_0051, -1, min, max, 0),
        (0xe142_0051, max, min, -1, 1), // QDADD, only the doubling saturates
        (0xe142_0051, max - 1, 1, max, 1),
        (0xe162_0051, max, max, 0, 1), // QDSUB, only the doubling saturates
        (0xe162_0051, min + 1, 1, min, 1),
        (0xe162_0051, -7, -2, -3, 0),
    ] {
        let e = run(
            &program(&[0xe094_6004, instruction, SVC]), // ADDS sets Z,C,V
            &[
                (1, lhs as u32),
                (2, rhs as u32),
                (4, min as u32),
                (7, RESULT_CALL),
            ],
            Stop::Result(result as u32),
        );
        let s = e.cpu;
        assert_eq!((s.n, s.z, s.c, s.v, s.q), (0, 1, 1, 1, q));
    }
}

fn halfword_products(run: Runner) {
    // B/T components are (2,-3) and (-4,5). Start the long accumulator
    // at -1 so a positive product carries out of both words.
    for (xy, product) in [(0, -8i32), (32, 12), (64, 10), (96, -15)] {
        let image = program(&[
            0xe160_0281 | xy, // SMULxy r0,r1,r2
            0xe105_0281 | xy, // SMLAxy r5,r1,r2,r0
            0xe144_3281 | xy, // SMLALxy r3,r4,r1,r2
            SVC,
        ]);
        let e = run(
            &image,
            &[
                (1, 0xfffd_0002),
                (2, 0x0005_fffc),
                (3, u32::MAX),
                (4, u32::MAX),
                (7, RESULT_CALL),
            ],
            Stop::Result(product as u32),
        );
        let r = e.cpu.r;
        let long = u64::from(r[4]) << 32 | u64::from(r[3]);
        assert_eq!(long, (product - 1) as u64);
        assert_eq!((r[5], e.cpu.q), ((product * 2) as u32, 0));
    }
    // The two multiplicands also hold the accumulator. The negative product
    // borrows from the upper word, and neither destination may be read late.
    let e = run(
        &program(&[0xe142_1281, SVC]),
        &[(1, 2), (2, 0xfffc), (7, RESULT_CALL)],
        Stop::Result(0),
    );
    assert_eq!((e.cpu.r[1], e.cpu.r[2], e.cpu.q), (0xffff_fffa, 0xfffb, 0));
}

fn word_products_and_overflow(run: Runner) {
    for (y, result) in [(0, -5i32), (64, 5)] {
        let image = program(&[
            0xe120_02a1 | y, // SMULWy r0,r1,r2
            0xe123_3281 | y, // SMLAWy r3,r1,r2,r3
            SVC,
        ]);
        let e = run(
            &image,
            &[(1, 0x10001), (2, 0x0005_fffc), (3, 7), (7, RESULT_CALL)],
            Stop::Result(result as u32),
        );
        assert_eq!((e.cpu.r[3], e.cpu.q), ((7 + result) as u32, 0));
    }
    let (min, max) = (0x8000_0000, 0x7fff_ffff);
    for (instruction, acc, lhs, rhs, result) in [
        (0xe100_0281, max, 1, 1, min), // SMLABB r0,r1,r2,r0
        (0xe100_0281, min, 1, 0xffff, max),
        (0xe120_0281, max, min, 0x8000, 0xbfff_ffff), // SMLAWB
        (0xe120_02c1, min, 0x10000, 0xffff_0000, max), // SMLAWT
    ] {
        let e = run(
            &program(&[instruction, SVC]),
            &[(0, acc), (1, lhs), (2, rhs), (7, RESULT_CALL)],
            Stop::Result(result),
        );
        assert_eq!(e.cpu.q, 1);
    }
}

fn sticky_q(run: Runner) {
    let initial = [
        (1, 0x7fff_ffff),
        (2, 1),
        (3, 0x1801),
        (4, 3),
        (6, 0x2000),
        (7, RESULT_CALL),
    ];
    let skipped = program(&[
        0x0102_0051, // QADDEQ would saturate
        0x0100_1282, // SMLABBEQ would overflow
        0x1142_2050, // QDADDNE r2,r0,r2 aliases the doubled operand
        SVC,
    ]);
    let e = run(&skipped, &initial, Stop::Result(0));
    assert_eq!((e.cpu.r[2], e.cpu.q), (2, 0));

    let mut image = program(&[
        0xe102_1051, // QADD r1,r1,r2 sets Q
        0xe12f_ff33, // BLX r3 to Thumb, including a data refill
        0xe3a0_1000, // MOV r1,#0
        0xe102_0051, // QADD r0,r1,r2 does not saturate
        0xe254_4001, // SUBS r4,r4,#1
        0x1aff_fffc, // BNE back to the non-saturating QADD
        SVC,
    ]);
    halves(&mut image, 0x1800, &[0x6835, 0x4770]); // LDR r5,[r6]; BX lr
    image.ram[0x2000] = 77;
    let e = run(&image, &initial, Stop::Result(1));
    assert_eq!((e.cpu.r[4], e.cpu.r[5], e.cpu.q), (0, 77, 1));
}

fn invalid_operands(run: Runner) {
    for word in [
        0xe10f_0051,
        0xe102_f051,
        0xe102_0151, // QADD with PC or reserved bits
        0xe160_1281,
        0xe120_12a1, // nonzero reserved accumulator
        0xe140_0281, // identical long destinations
        0xe100_0f81,
        0xe100_028f,
        0xe120_f281,
        0xe16f_0281, // PC operands
        0xe142_1291,
        0xf102_0051, // invalid multiply pattern and condition
    ] {
        let e = run(&program(&[word]), &[], Stop::Instruction(word));
        assert_eq!((e.pc, e.cpu.q), (0x1000, 0));
    }
}

#[test]
fn dsp_contract_in_interpreter() {
    example(interpret);
    saturation(interpret);
    halfword_products(interpret);
    word_products_and_overflow(interpret);
    sticky_q(interpret);
    invalid_operands(interpret);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn saturation_and_sticky_q_lockstep_and_cached() {
    example(check);
    saturation(check);
    sticky_q(check);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn signed_products_lockstep_and_cached() {
    halfword_products(check);
    word_products_and_overflow(check);
    invalid_operands(check);
}
