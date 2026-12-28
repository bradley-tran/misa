use super::*;

fn word(image: &mut ArmImage, at: usize, value: u32) {
    image.ram[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn addressing_modes(run: Runner) {
    // Store {r0,r5,lr} through r4 and reload {r1,r6,r9} through r8.
    for (mode, start, updated) in [
        (0xe800_0000, 0x2008, 0x2004), // DA
        (0xe880_0000, 0x2010, 0x201c), // IA
        (0xe900_0000, 0x2004, 0x2004), // DB
        (0xe980_0000, 0x2014, 0x201c), // IB
    ] {
        for w in [0, 1 << 21] {
            let image = program(&[mode | w | 0x0004_4021, mode | w | 0x0018_0242, SVC]);
            let e = run(
                &image,
                &[
                    (0, 11),
                    (4, 0x2010),
                    (5, 22),
                    (7, RESULT_CALL),
                    (8, 0x2010),
                    (14, 33),
                ],
                Stop::Result(11),
            );
            let r = e.cpu.r;
            let end = if w == 0 { 0x2010 } else { updated };
            assert_eq!((r[4], r[8]), (end, end));
            assert_eq!((r[1], r[6], r[9]), (11, 22, 33));
            assert_eq!(
                &e.ram[start..start + 12],
                &[11, 0, 0, 0, 22, 0, 0, 0, 33, 0, 0, 0]
            );
        }
    }

    // All fifteen registers, including SP and the base, without writeback.
    let image = program(&[0xe88a_7fff, 0xe3a0_5000, 0xe89a_7fff, SVC]);
    let e = run(
        &image,
        &[(5, 42), (7, RESULT_CALL), (10, 0x2000)],
        Stop::Result(0),
    );
    assert_eq!((e.cpu.r[5], e.cpu.r[10], e.cpu.r[13]), (42, 0x2000, ARM_SP));
}

fn overlapping_bases(run: Runner) {
    // Both stores must save the original base before advancing it.
    let e = run(
        &thumb(&[0xc001, 0xdf00]),
        &[(0, 0x2000), (7, RESULT_CALL)],
        Stop::Result(0x2004),
    );
    assert_eq!(&e.ram[0x2000..0x2004], &0x2000u32.to_le_bytes());
    let e = run(
        &program(&[0xe8a2_0014, 0xe8b1_0001, SVC]), // STMIA r2!,{r2,r4}; LDMIA r1!,{r0}
        &[(1, 0x2000), (2, 0x2000), (4, 42), (7, RESULT_CALL)],
        Stop::Result(0x2000),
    );
    assert_eq!(
        (e.cpu.r[1], e.cpu.r[2], e.ram[0x2004]),
        (0x2004, 0x2008, 42)
    );

    // LDMIA r1,{r0,r1,r5}. The third word uses the original address even
    // when r1 has changed. On a fault the new r1 remains visible.
    for mut image in [program(&[0xe891_0023, SVC]), thumb(&[0xc923, 0xdf00])] {
        word(&mut image, 0x2ff8, 42);
        word(&mut image, 0x2ffc, 99);
        word(&mut image, 0x3000, 77);
        let initial = [(1, 0x2ff8), (5, 11), (7, RESULT_CALL)];
        let e = run(&image, &initial, Stop::Read(0x3000));
        assert_eq!(
            (e.pc, e.cpu.r[0], e.cpu.r[1], e.cpu.r[5]),
            (0x1000, 42, 99, 11)
        );
        image.permissions[3] = FLAT_R;
        let e = run(&image, &initial, Stop::Result(42));
        assert_eq!((e.cpu.r[1], e.cpu.r[5]), (99, 77));
    }
}

fn faults(run: Runner) {
    // STMDB r5! (ARM) and STMIA r5! (Thumb) reach the same page boundary.
    for (image, base) in [
        (program(&[0xe925_00c2]), 0x3004),
        (thumb(&[0xc5c2]), 0x2ff8),
    ] {
        let e = run(
            &image,
            &[(1, 11), (5, base), (6, 22), (7, 33)],
            Stop::Write(0x3000),
        );
        assert_eq!((e.pc, e.cpu.r[5]), (0x1000, base));
        assert_eq!(
            &e.ram[0x2ff8..0x3004],
            &[11, 0, 0, 0, 22, 0, 0, 0, 0, 0, 0, 0]
        );
    }
    for mut image in [program(&[0xe8b5_00c2]), thumb(&[0xcdc2])] {
        word(&mut image, 0x2ff8, 11);
        word(&mut image, 0x2ffc, 22);
        let e = run(&image, &[(5, 0x2ff8), (7, 99)], Stop::Read(0x3000));
        assert_eq!(
            (e.cpu.r[1], e.cpu.r[5], e.cpu.r[6], e.cpu.r[7]),
            (11, 0x2ff8, 22, 99)
        );
    }
    let e = run(
        &program(&[0xe9a1_000c]),
        &[(1, 0x2001)],
        Stop::Alignment(0x2005),
    );
    assert_eq!(e.cpu.r[1], 0x2001);
    run(&thumb(&[0xc903]), &[(1, 0x2002)], Stop::Alignment(0x2002));
}

fn control_flow(run: Runner) {
    let mut image = program(&[
        0x0925_0001, // skipped STMDBEQ r5!,{r0}
        0x08b4_8000, // skipped LDMIAEQ r4!,{pc} from unmapped RAM
        0xe8b5_8001, // LDMIA r5!,{r0,pc}
    ]);
    code(&mut image, 0x1100, &[SVC]);
    halves(&mut image, 0x1200, &[0xdf00]);
    word(&mut image, 0x2010, 42);
    let initial = [(0, 99), (5, 0x2010), (7, RESULT_CALL)];
    for target in [0x1100, 0x1201] {
        word(&mut image, 0x2014, target);
        let e = run(&image, &initial, Stop::Result(42));
        assert_eq!(
            (e.pc, e.thumb, e.cpu.r[5]),
            (target & !1, target & 1 != 0, 0x2018)
        );
        assert_eq!(e.ram, image.ram);
    }
    word(&mut image, 0x2014, 0x1102);
    let e = run(&image, &initial, Stop::Target(0x1102));
    assert_eq!(
        (e.pc, e.thumb, e.cpu.r[0], e.cpu.r[5]),
        (0x1008, false, 42, 0x2010)
    );
}

#[test]
fn transfer_contract_in_interpreter() {
    addressing_modes(interpret);
    overlapping_bases(interpret);
    faults(interpret);
    control_flow(interpret);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn addressing_and_base_overlap_lockstep_and_cached() {
    addressing_modes(check);
    overlapping_bases(check);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn faults_and_control_flow_lockstep_and_cached() {
    faults(check);
    control_flow(check);
}
