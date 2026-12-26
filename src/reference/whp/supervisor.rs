//! Small supervisor programs that isolate individual context changes.
use super::*;

const EXIT: [u32; 3] = [0x4d49_58b7, 0x3418_8893, 0x0000_0073]; // li a7,RESULT_CALL; ecall
const SRET: u32 = 0x1020_0073;
const FENCE_I: u32 = 0x0000_100f;
const SFENCE: u32 = 0x1200_0073;

fn bare(code: &[u32]) -> Image {
    let mut image = Image::bare(CODE_VA);
    map_code(&mut image, CODE_VA, code);
    image
}

// Root at 0x2000. Identity S megapage below 4 MiB and a separate leaf
// table for the first pages at 0x4000_0000. x6 = VA, x7 = leaf table PA.
fn paged(body: &[u32], leaves: &[u32]) -> Image {
    let mut code = vec![
        0x8000_02b7,
        0x0022_8293, // li x5,0x80000002
        0x1802_9073, // csrw satp,x5
        0x4000_0337,
        0x0000_33b7,
    ];
    code.extend(body);
    let mut image = bare(&code);
    map_code(&mut image, 0x2000, &[15]);
    map_code(&mut image, 0x2400, &[0xc01]);
    map_code(&mut image, 0x3000, leaves);
    image
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn satp_write_changes_the_next_instruction() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let mut image = bare(&[0x8000_02b7, 0x0022_8293, 0x1802_9073, BREAKPOINT]);
    map_code(&mut image, 0x2000, &[0xc01]); // root -> leaf table at 0x3000
    map_code(&mut image, 0x3004, &[0x100b]); // code now at PA 0x4000
    map_code(&mut image, 0x400c, &[0x02a0_0513]);
    map_code(&mut image, 0x4010, &EXIT);
    assert_eq!(check(&image).outcome, Outcome::Result(42));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn sret_rejects_a_cached_supervisor_block_in_user_mode() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let mut image = paged(
        &[
            0x1050_1073, // stvec = 0
            0x0003_00e7, // call the S-only page
            0x1413_1073, // sepc = x6
            SRET,        // try the same page as U
        ],
        &[0x100b],
    );
    map_code(&mut image, 0x4000, &[0x0015_0513, 0x0000_8067]); // addi a0,a0,1; ret
    map_code(&mut image, 0, &EXIT);
    let report = check(&image);
    assert_eq!(report.outcome, Outcome::Result(1));
    let c = report.cpu;
    assert_eq!(
        (c.user, c.sepc, c.scause, c.stval),
        (0, 0x4000_0000, 12, 0x4000_0000)
    );
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn trap_revokes_user_data_before_running_supervisor_handler() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let mut image = paged(&[0x1050_1073, 0x1413_1073, SRET], &[0x101b, 0x1413]);
    map_code(
        &mut image,
        0x4000,
        &[
            0x4000_13b7,
            0x0003_a503,
            0x0000_0073, // x7 = user VA; lw a0,0(x7); ecall
        ],
    );
    map_code(&mut image, 0x5000, &[42]);
    map_code(
        &mut image,
        0,
        &[
            0x0000_62b7,
            0x1052_9073, // stvec = 0x6000
            0x0003_a583,
            BREAKPOINT, // lw a1,0(x7) must trap with SUM clear
        ],
    );
    map_code(&mut image, 0x6000, &EXIT);
    let report = check(&image);
    assert_eq!(report.outcome, Outcome::Result(42));
    let c = report.cpu;
    assert_eq!((c.x[11], c.scause, c.stval), (0, 13, 0x4000_1000));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn same_root_remap_then_revoke_execute() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let mut image = paged(
        &[
            0x0003_00e7, // jalr ra,x6 -> first implementation
            0x0000_1537,
            0x40b5_0513, // x10 = 0x140b (RX at PA 0x5000)
            0x00a3_a023, // sw x10,0(x7)
            SFENCE | 6 << 15 | 5 << 20,
            0x0003_00e7, // same PC -> new implementation
            0x0000_1537,
            0x4035_0513, // now read-only
            0x00a3_a023,
            SFENCE,
            0x0003_00e7,
            BREAKPOINT,
        ],
        &[0x100b],
    );
    map_code(&mut image, 0x4000, &[0x0015_8593, 0x0000_8067]); // x11 += 1; ret
    map_code(&mut image, 0x5000, &[0x0025_8593, 0x0000_8067]); // x11 += 2; ret
    let report = check(&image);
    let c = report.cpu;
    assert_eq!(report.outcome, Outcome::Trap);
    assert_eq!(
        (c.x[11], c.sepc, c.scause, c.stval),
        (3, 0x4000_0000, 12, 0x4000_0000)
    );
    assert_eq!(report.ram[0x3000 / 4], 0x1403); // denied fetch did not set A
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn status_changes_revoke_cached_loads_without_a_fence() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    for (status, pte) in [(SUM, 0x1013), (MXR, 0x1009)] {
        let mut image = paged(
            &[
                status | 0x2b7, // lui x5,SUM or MXR
                0x1002_a073,    // csrs sstatus,x5
                0x0003_2503,    // lw x10,0(x6)
                0x1002_b073,    // csrc sstatus,x5
                0x0003_2583,    // lw x11,0(x6)
                BREAKPOINT,
            ],
            &[pte],
        );
        map_code(&mut image, 0x4000, &[42]);
        let c = check(&image).cpu;
        assert_eq!(
            (c.x[10], c.x[11], c.scause, c.stval),
            (42, 0, 13, 0x4000_0000)
        );
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn bare_switch_and_atomic_physical_aliases() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let image = paged(
        &[
            0x0000_41b7, // x3 = identity alias of the high page
            0x02a0_0213, // x4 = 42
            amo(2, 0, 6, 0),
            amo(3, 10, 3, 4), // SC through a different VA, same physical word
            0x0003_2583,      // lw x11,0(x6), cache it
            amo(2, 0, 6, 0),
            0x1800_1073,      // csrw satp,zero
            amo(3, 12, 3, 0), // reservation gone
            0x0003_2683,      // now out of RAM in Bare mode
            BREAKPOINT,
        ],
        &[0x1007],
    );
    let c = check(&image).cpu;
    assert_eq!((c.x[10], c.x[11], c.x[12]), (0, 42, 1));
    assert_eq!((c.scause, c.stval), (5, 0x4000_0000));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn fence_i_refetches_the_next_instruction() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let mut code = vec![
        0x0000_0297, // auipc x5,0
        0x0020_03b7,
        0x5133_8393, // x7 = encoding of addi a0,zero,2
        0x0072_aa23, // sw x7,20(x5)
        FENCE_I,
        0x0010_0513,
    ];
    code.extend(EXIT);
    assert_eq!(check(&bare(&code)).outcome, Outcome::Result(2));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn csr_forms_and_illegal_access() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let c = check(&bare(&[
        0x1401_d2f3, // csrrwi x5,sscratch,3
        0x1402_6373, // csrrsi x6,sscratch,4
        0x1400_f3f3, // csrrci x7,sscratch,1
        0x1403_1473, // csrrw x8,sscratch,x6
        0x1404_24f3, // csrrs x9,sscratch,x8
        0x1404_b4f3, // csrrc x9,sscratch,x9 (aliased)
        0x1050_2073, // csrrs zero,stvec,zero must not install zero vector
        0x3000_2573, // mstatus is inaccessible
    ]))
    .cpu;
    assert_eq!(&c.x[5..10], &[0, 3, 7, 6, 7]);
    assert_eq!((c.sscratch, c.scause, c.stval), (4, 2, 0x3000_2573));
    for word in [SRET, SFENCE, 0x1800_2073, 0x1000_1073] {
        let mut image = bare(&[
            0x1050_1073, // explicitly install stvec = 0
            0x0000_22b7,
            0x1412_9073, // sepc = 0x2000
            0x1001_5073, // sstatus = SIE
            SRET,
        ]);
        map_code(&mut image, 0, &EXIT);
        map_code(&mut image, 0x2000, &[word, BREAKPOINT]);
        let report = check(&image);
        assert_eq!(report.outcome, Outcome::Result(0));
        let c = report.cpu;
        assert_eq!((c.sepc, c.scause, c.stval, c.user), (0x2000, 2, word, 0));
        assert_eq!(c.sstatus, 0);
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn nested_supervisor_traps_and_unfetchable_vector() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let mut image = bare(&[0x1050_1073, 0x1001_5073, BREAKPOINT]);
    map_code(
        &mut image,
        0,
        &[
            0x1000_2573, // save first trap's sstatus in a0
            0x0000_22b7,
            0x1052_9073, // stvec = 0x2000
            0x0040_0337,
            0x0003_2383, // lw x7,0(x6) at PA 4 MiB
        ],
    );
    map_code(&mut image, 0x2000, &EXIT);
    let report = check(&image);
    assert_eq!(report.outcome, Outcome::Result(SPP | SPIE));
    let c = report.cpu;
    assert_eq!(
        (c.sstatus, c.sepc, c.scause, c.stval),
        (SPP, 16, 5, 0x400000)
    );

    let image = bare(&[0x0040_02b7, 0x1052_9073, BREAKPOINT]);
    for backend in Backend::BENCH {
        let mut vm = Machine::from_image(&image, backend).unwrap();
        vm.cpu().blocks_left = 5;
        assert_eq!(vm.run().unwrap_err(), "guest block limit reached");
    }
}
