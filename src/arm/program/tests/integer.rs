use super::*;

#[test]
fn register_counts_follow_executed_operands_and_writeback() {
    let image = program(&[
        0x0035_4291, // skipped MLAS r5,r1,r2,r4 (Z clear)
        0xe025_4191, // MLA r5,r1,r1,r4
        0xe92d_0030, // PUSH {r4,r5}
        0xe8bd_0044, // POP {r2,r6}
        0xe1a0_0312, // MOV r0,r2,LSL r3
        SVC,
    ]);
    let e = interpret(&image, &[(7, RESULT_CALL)], Stop::Result(0));
    // PUSH and POP each read SP twice for addresses and once for writeback.
    assert_eq!(e.reads, [0, 2, 1, 1, 2, 1, 0, 0, 0, 0, 0, 0, 0, 6, 0]);
    assert_eq!(e.writes, [1, 0, 1, 0, 0, 1, 1, 0, 0, 0, 0, 0, 0, 2, 0]);
}

fn arithmetic(run: Runner) {
    let mut words = vec![
        0xe351_0001, // CMP r1,#1
        0xe0b1_4002, // ADCS r4,r1,r2
        0xe0d4_5003, // SBCS r5,r4,r3
        0xe0f5_6003, // RSCS r6,r5,r3
        0xe276_8000, // RSBS r8,r6,#0
        0xe131_0002, // TEQ r1,r2
        0xe172_0003, // CMN r2,r3
        0xe16f_9f13, // CLZ r9,r3
        0xe16f_af10, // CLZ r10,r0
    ];
    for count in [0, 1, 31, 32, 33, 63, 64, 255] {
        words.push(0xe3a0_b000 | count);
        for kind in 0..4 {
            words.push(0xe1b0_cb11 | (kind << 5)); // MOVS ip,r1,<shift> fp
        }
    }
    words.extend([0xe3a0_002b, SVC]);
    let e = run(
        &program(&words),
        &[(1, 0x8000_0001), (2, 0x7fff_ffff), (3, 4), (7, RESULT_CALL)],
        Stop::Result(43),
    );
    assert_eq!((e.cpu.r[4], e.cpu.r[5], e.cpu.r[6]), (1, 0xffff_fffd, 6));
    assert_eq!((e.cpu.r[9], e.cpu.r[10]), (29, 32));

    let e = run(
        &program(&[
            0xe014_0291, // MULS r4,r1,r2
            0xe035_4291, // MLAS r5,r1,r2,r4
            0xe097_6291, // UMULLS r6,r7,r1,r2
            0xe0b7_6291, // UMLALS r6,r7,r1,r2
            0xe0d9_8291, // SMULLS r8,r9,r1,r2
            0xe0f9_8291, // SMLALS r8,r9,r1,r2
            0xe1a0_0007, // MOV r0,r7
            0xe1a0_7003,
            SVC,
        ]),
        &[(1, u32::MAX), (2, 2), (3, RESULT_CALL)],
        Stop::Result(3),
    );
    assert_eq!((e.cpu.r[4], e.cpu.r[5]), (u32::MAX - 1, u32::MAX - 3));
    assert_eq!(
        (e.cpu.r[6], e.cpu.r[8], e.cpu.r[9]),
        (0xffff_fffc, 0xffff_fffc, u32::MAX)
    );
}

fn transfers(run: Runner) {
    let e = run(
        &program(&[0xe101_2093, 0x0141_2094, 0xe141_0094, SVC]),
        &[(1, 0x2000), (3, 0x1234_002b), (4, 255), (7, RESULT_CALL)],
        Stop::Result(43),
    );
    assert_eq!(&e.ram[0x2000..0x2004], &0x1234_00ffu32.to_le_bytes());
    assert_eq!(e.cpu.r[2], 0);
    run(
        &program(&[0xe101_2093]),
        &[(1, 0x1000)],
        Stop::Write(0x1000),
    );
    let mut image = program(&[
        0xe1c1_20b2, // STRH r2,[r1,#2]
        0xe1d1_30b2, // LDRH r3,[r1,#2]
        0xe1d1_40d2, // LDRSB r4,[r1,#2]
        0xe1d1_50f2, // LDRSH r5,[r1,#2]
        0xe1c1_40f8, // STRD r4,r5,[r1,#8]
        0xe1c1_80d8, // LDRD r8,r9,[r1,#8]
        0xe7a1_2106, // STR r2,[r1,r6,lsl #2]!
        0xe611_6106, // LDR r6,[r1],-r6,lsl #2
        0xe28f_0004, // ADD r0,pc,#4
        0xe1a0_f000, // MOV pc,r0
        0xffff_ffff,
        0xe59f_f000, // LDR pc,[pc]
        0xffff_ffff,
        0x1101,
    ]);
    halves(&mut image, 0x1100, &[0x202b, 0xdf00]);
    let e = run(
        &image,
        &[(1, 0x2000), (2, 0x1234_80fe), (6, 5), (7, RESULT_CALL)],
        Stop::Result(43),
    );
    assert_eq!(
        &e.cpu.r[1..7],
        &[
            0x2000,
            0x1234_80fe,
            0x80fe,
            0xffff_fffe,
            0xffff_80fe,
            0x1234_80fe
        ]
    );
    assert_eq!(e.cpu.r[8..10], e.cpu.r[4..6]);
    assert!(e.thumb);
    let e = run(
        &program(&[0xe0d1_20b2]),
        &[(1, 0x2001)],
        Stop::Alignment(0x2001),
    );
    assert_eq!(e.cpu.r[1], 0x2001);
    let e = run(
        &program(&[0x01d1_20b0, 0xe1f1_20b2]),
        &[(1, 0x2ffe), (2, 17)],
        Stop::Read(0x3000),
    );
    assert_eq!((e.cpu.r[1], e.cpu.r[2]), (0x2ffe, 17));
}

#[test]
fn arm_integer_reference() {
    arithmetic(interpret);
    transfers(interpret);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn arm_integer_lockstep_and_cached() {
    arithmetic(check);
    transfers(check);
}
