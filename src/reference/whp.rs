//! Replay the same images in diagnostic and normal block modes on each backend.
use super::*;
use crate::machine::{Machine, Report, WHP};

mod linux;
mod supervisor;

const BREAKPOINT: u32 = 0x0010_0073;

fn compare(reference: &Reference, cpu: &Cpu, ram: &[u32]) -> Result<(), String> {
    if cpu.guest_state() != reference.cpu.guest_state() {
        for (i, (&got, &expected)) in cpu.x.iter().zip(&reference.cpu.x).enumerate() {
            if got != expected {
                return Err(format!("x{i} = {got:#010x}, expected {expected:#010x}"));
            }
        }
        return Err(format!(
            "guest state {cpu:#x?}, expected {:#x?}",
            reference.cpu
        ));
    }
    if ram != reference.ram {
        let i = ram
            .iter()
            .zip(&reference.ram)
            .position(|(a, b)| a != b)
            .unwrap();
        return Err(format!(
            "memory at PA {:#010x} = {:#010x}, expected {:#010x}",
            i * 4,
            ram[i],
            reference.ram[i]
        ));
    }
    Ok(())
}

fn lockstep(image: &Image, backend: Backend) -> (Reference, Outcome) {
    let mut vm = Machine::from_image(image, backend).unwrap();
    let mut reference = Reference::new(image);
    for _ in 0..BLOCK_LIMIT {
        let pc = reference.cpu.pc;
        let expected = reference.step();
        let fail = |error: String| -> ! {
            let insn = reference
                .instruction
                .map(|w| format!("{w:#010x}"))
                .unwrap_or_else(|| "fetch fault".into());
            panic!(
                "{} at guest PC {pc:#010x}, instruction {insn}: {error}",
                backend.name()
            );
        };
        let outcome = vm.step().unwrap_or_else(|e| fail(e));
        let cpu = *vm.cpu();
        compare(&reference, &cpu, vm.ram()).unwrap_or_else(|e| fail(e));
        if outcome != expected {
            fail(format!("exit {outcome:?}, expected {expected:?}"));
        }
        if let Some(outcome) = outcome {
            return (reference, outcome);
        }
    }
    panic!("reference run timed out");
}

fn check(image: &Image) -> Report {
    let mut first: Option<Report> = None;
    for backend in Backend::BENCH {
        let (reference, outcome) = lockstep(image, backend);
        let report = Machine::from_image(image, backend).unwrap().run().unwrap();
        assert_eq!(report.outcome, outcome);
        compare(&reference, &report.cpu, &report.ram)
            .unwrap_or_else(|e| panic!("{} normal blocks: {e}", backend.name()));
        if let Some(previous) = &first {
            previous.compare(&report).unwrap();
        } else {
            first = Some(report);
        }
    }
    first.unwrap()
}

fn map_code(image: &mut Image, start: u32, code: &[u32]) {
    let data = object::pod::bytes_of_slice(code);
    image
        .segment(start, data.len() as u32, R | X, data)
        .unwrap();
}

fn program(start: u32, code: &[u32]) -> Image {
    let mut image = Image::new(start);
    map_code(&mut image, start, code);
    image
}

fn run(code: &[u32]) -> Cpu {
    check(&program(CODE_VA, code)).cpu
}

fn amo(op: u32, rd: u32, rs1: u32, rs2: u32) -> u32 {
    op << 27 | rs2 << 20 | rs1 << 15 | 2 << 12 | rd << 7 | 0x2f
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn atomic_words_and_reservations() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let mut code = vec![
        0xffc1_0193,               // x3 = sp - 4
        0xff81_0213,               // x4 = sp - 8
        0x8000_02b7,               // x5 = INT_MIN
        0x0070_0313,               // x6 = 7
        amo(2, 0, 3, 0) | 1 << 26, // lr.w.aq x0
        0x0000_100f,               // FENCE.I and a dispatch miss preserve the reservation
        amo(3, 7, 3, 5) | 1 << 25, // sc.w.rl succeeds
        amo(3, 8, 3, 6),           // second SC fails
        amo(2, 9, 3, 0),
        amo(3, 10, 4, 6), // wrong word, consumes reservation
        amo(3, 11, 3, 6),
        amo(2, 0, 3, 0),
        0x0062_0023, // sb x6,0(x4) also clears it
        amo(3, 12, 3, 6),
        amo(2, 0, 3, 0),
        amo(1, 0, 4, 5), // amoswap.w x0
        amo(3, 13, 3, 6),
        amo(2, 0, 3, 0),
        amo(2, 0, 4, 0), // replace the first reservation
        amo(3, 14, 3, 6),
    ];
    for op in [0, 1, 4, 8, 12, 16, 20, 24, 28] {
        code.push(0x0051_a023); // sw x5,0(x3)
        code.push(amo(op, 15, 3, 6) | 3 << 25); // aqrl
        code.push(0x0001_a803); // lw x16,0(x3)
    }
    code.extend([amo(0, 6, 3, 6), amo(1, 3, 3, 6), BREAKPOINT]);
    let c = run(&code);
    assert_eq!(&c.x[7..15], &[0, 1, 0x8000_0000, 1, 1, 1, 1, 1]);
    assert_eq!((c.x[3], c.x[6]), (0x8000_0007, 0x8000_0000));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn atomic_faults_are_precise_even_for_failed_sc_or_discarded_results() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    for (op, cause, bad_alignment) in [(2, 13, 4), (3, 15, 6), (0, 15, 6)] {
        let cpu = run(&[amo(op, 0, 0, 0), BREAKPOINT]);
        assert_eq!((cpu.scause, cpu.stval), (cause, 0));
        let cpu = run(&[0x0010_0193, amo(op, 3, 3, 0), BREAKPOINT]);
        assert_eq!((cpu.scause, cpu.stval, cpu.x[3]), (bad_alignment, 1, 1));
    }
    for word in [amo(3, 3, 3, 0), amo(1, 3, 3, 0)] {
        let c = run(&[0x0000_1197, word, BREAKPOINT]); // x3 = PC + 4096 (unmapped)
        assert_eq!((c.scause, c.stval, c.x[3]), (15, 0x2000, 0x2000));
        let c = run(&[0x0000_0197, word, BREAKPOINT]); // x3 = PC (RX)
        assert_eq!((c.scause, c.stval, c.x[3]), (15, CODE_VA, CODE_VA));
    }
    for word in [amo(2, 0, 0, 1), amo(5, 0, 0, 0), amo(1, 0, 0, 0) | 1 << 12] {
        let c = run(&[word]);
        assert_eq!((c.scause, c.stval), (2, word));
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn checksum_elf() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let report = check(&Image::load(CHECKSUM).unwrap());
    assert_eq!(report.outcome, Outcome::Result(0x6b5a_d6ad));
    assert!(report.translations < BLOCK_LIMIT as usize - report.cpu.blocks_left as usize);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn supervisor_elf() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let report = check(&Image::load_supervisor(SUPERVISOR).unwrap());
    assert_eq!(report.outcome, Outcome::Result(43));
    assert_eq!(report.cpu.x[18], 42);
    assert_eq!(report.cpu.user, 0);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn integer_operations_and_aliases() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let mut code = vec![
        0x8000_01b7, // x3 = INT_MIN
        0xfff0_0213, // x4 = -1
        0xfff1_8293, // x5 = INT_MAX
        0x0200_0313, // x6 = 32
        0x0010_0393, // x7 = 1
        0xfff0_0013, // discarded
        0xffff_f417, // auipc x8,-4096
        0x0ff0_000f, // fence
    ];
    for a in [0, 3, 4, 5, 6, 7] {
        let base = a << 15 | 9 << 7;
        for b in [0, 3, 4, 5, 6, 7] {
            for f in 0..8 {
                code.push(b << 20 | base | f << 12 | 0x33);
                code.push(b << 20 | base | f << 12 | 0x0200_0033); // all RV32M operations
            }
            code.push(0x4000_0033 | b << 20 | base); // sub
            code.push(0x4000_5033 | b << 20 | base); // sra
        }
        for f in 0..8 {
            let imm = if f == 1 || f == 5 { 31 } else { 0xfff };
            code.push(imm << 20 | base | f << 12 | 0x13);
        }
        code.push(0x41f0_5013 | base); // srai by 31
    }
    code.extend([0x0031_81b3, 0x0042_4233, BREAKPOINT]); // rd=rs1=rs2
    let cpu = run(&code);
    assert_eq!((cpu.x[0], cpu.x[3], cpu.x[4], cpu.x[8]), (0, 0, 0, 24));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn narrow_memory_and_wrapping_addresses() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let code = [
        0xf800_0293, // x5 = -128
        0xfe51_2e23, // sw x5,-4(sp)
        0xffc1_0303, // lb x6,-4(sp)
        0xffc1_4383, // lbu x7,-4(sp)
        0xfe01_0fa3, // sb x0,-1(sp)
        0xfe51_1f23, // sh x5,-2(sp)
        0xffe1_1403, // lh x8,-2(sp)
        0xffe1_5483, // lhu x9,-2(sp)
        0xffc1_2503, // lw x10,-4(sp)
        0xfff0_0593, // x11 = -1
        0x0015_c583, // lbu x11,1(x11) wraps to VA 0
        BREAKPOINT,
    ];
    let mut image = program(CODE_VA, &code);
    image.segment(0, 1, R, &[42]).unwrap();
    let x = check(&image).cpu.x;
    assert_eq!(
        &x[6..12],
        &[0xffff_ff80, 128, 0xffff_ff80, 0xff80, 0xff80_ff80, 42]
    );
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn control_flow_across_pages_and_colliding_dispatch_slots() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let mut code = vec![0xfff0_0193]; // x3 = -1
    for f in [0, 1, 4, 5, 6, 7] {
        for (a, b) in [(3, 0), (0, 3), (3, 3)] {
            code.push(b << 20 | a << 15 | f << 12 | 0x463); // branch +8
            code.push(0x0015_0513); // addi a0,a0,1
        }
    }
    code.extend([
        0x0000_1163, // bne zero,zero,+2 (misaligned, not taken)
        0x0000_0297, // auipc x5,0
        0x0092_82e7, // jalr x5,9(x5) clears bit zero, rd aliases rs1
        BREAKPOINT,
    ]);
    let image = program(0x1ffc, &code); // fall through to the next page
    assert_eq!(check(&image).cpu.x[10], 9);

    let mut image = program(
        CODE_VA,
        &[
            0x0020_0293, // x5 = 2
            0x0000_40ef, // jal ra,+0x4000
            0xfff2_8293, // --x5
            0xfe02_9ce3, // bne x5,zero,-8
            BREAKPOINT,
        ],
    );
    map_code(&mut image, CODE_VA + 0x4004, &[0x0000_8067]); // ret
    let report = check(&image);
    assert_eq!(report.cpu.x[5], 0);
    assert_eq!(report.cpu.scause, 3);
    // Entry, return, decrement/branch, call, retranslated return, breakpoint.
    assert_eq!(report.translations, 6);

    let mut image = program(0xffff_fffc, &[0x0010_0513]);
    map_code(&mut image, 0, &[BREAKPOINT]);
    assert_eq!(check(&image).cpu.sepc, 0);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn precise_exceptions() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    for (word, cause, value) in [
        (0x0000_0163, 0, CODE_VA + 6), // taken beq +2
        (0x0020_02ef, 0, CODE_VA + 6), // jal x5,+2
        (0x0002_82e7, 0, 2),           // jalr x5,0(x5)
        (0xffff_ffff, 2, 0xffff_ffff),
        (0x0400_1033, 2, 0x0400_1033), // reserved OP
        (0x0200_1013, 2, 0x0200_1013), // invalid shift
        (0x0000_200f, 2, 0x0000_200f), // unsupported MISC-MEM
        (0x1200_0073, 2, 0x1200_0073), // no SFENCE.VMA for fixed images
        (0x1410_22f3, 2, 0x1410_22f3), // likewise for the demo's CSR reads
        (BREAKPOINT, 3, CODE_VA + 4),
        (0xffd1_1283, 4, 0x7fff_fffd), // lh
        (0xffe1_2283, 4, 0x7fff_fffe), // lw
        (0xfe51_1ea3, 6, 0x7fff_fffd), // sh
        (0xfe51_2f23, 6, 0x7fff_fffe), // sw
        (0x0000_0073, 9, 0),
        (0x0000_0003, 13, 0), // lb x0,0(zero)
        (0x0000_2283, 13, 0), // lw x5,0(zero)
        (0x0050_0023, 15, 0), // sb x5,0(zero)
    ] {
        let cpu = run(&[0x0020_0293, word, 0x0012_8293, BREAKPOINT]);
        assert_eq!(
            (cpu.sepc, cpu.scause, cpu.stval, cpu.x[5]),
            (CODE_VA + 4, cause, value, 2)
        );
    }
    let cpu = run(&[0x0000_0297, 0x0052_9023, BREAKPOINT]); // sh to RX text
    assert_eq!((cpu.scause, cpu.stval), (15, CODE_VA));
    // A fault takes priority over an illegal instruction later in the block.
    let cpu = run(&[0x0000_2003, 0xffff_ffff]);
    assert_eq!((cpu.sepc, cpu.scause), (CODE_VA, 13));
    let cpu = run(&[0xffc1_00e7]); // jalr ra,-4(sp) executes from NX stack
    assert_eq!(
        (cpu.sepc, cpu.scause, cpu.x[1]),
        (0x7fff_fffc, 12, CODE_VA + 4)
    );
    let cpu = check(&program(0x1ffc, &[0x0010_0513])).cpu;
    assert_eq!(
        (cpu.sepc, cpu.scause, cpu.stval, cpu.x[10]),
        (0x2000, 12, 0x2000, 1)
    );
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn block_budget_precedes_fetch_of_the_next_page() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let image = program(0x1ffc, &[0x0010_0513]); // fall through to unmapped page
    for backend in Backend::ALL {
        let mut vm = Machine::from_image(&image, backend).unwrap();
        vm.cpu().blocks_left = 1;
        assert_eq!(vm.run().unwrap_err(), "guest block limit reached");
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn full_code_cache_discards_old_dispatch_targets() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    // Save a return PC at offset 8. After crossing the first page the
    // long sequence only uses page offsets divisible by 256, so the call
    // target's dispatch slot can only be evicted by a cache flush.
    let mut code = vec![
        0x0020_0293, // x5 = 2
        0x0040_006f, // jump +4 to create a block boundary
        0x0000_0317, // auipc x6,0
        0xfff2_8293, // --x5
        0x0002_8463, // beq x5,zero,+8
        0x0080_006f, // jump over breakpoint
        BREAKPOINT,
    ];
    code.extend(std::iter::repeat_n(0xffc1_2003, 22_000)); // lw x0,-4(sp)
    code.push(0x0003_0067); // jump back to x6
    let image = program(CODE_VA, &code);
    let mut first: Option<Report> = None;
    for backend in Backend::ALL {
        let report = Machine::from_image(&image, backend).unwrap().run().unwrap();
        assert!(report.code_bytes > SHADOW - CODE_CACHE && report.flushes > 0);
        assert_eq!(
            (report.cpu.sepc, report.cpu.scause, report.cpu.x[5]),
            (CODE_VA + 24, 3, 0)
        );
        if let Some(previous) = &first {
            previous.compare(&report).unwrap();
        } else {
            first = Some(report);
        }
    }
}
