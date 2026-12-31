use super::*;
use crate::{
    arm::reference::supervisor::translate,
    arm_system::{self as arm, mmu},
};

const ELF: &[u8] = include_bytes!("../../../../tests/fixtures/arm-supervisor.elf");
const USER: u32 = 0x4000_0000;
const RESULT: Stop = Stop::Result(43);

mod roots;

struct Case {
    image: ArmImage,
    cpu: State,
    sys: System,
}

impl Case {
    fn fixture() -> Self {
        Self {
            image: ArmImage::load_supervisor(ELF).unwrap(),
            cpu: State::default(),
            sys: System::initial(),
        }
    }

    fn bare(words: &[u32]) -> Self {
        let mut image = program(words);
        // All four exception vectors jump to a common result stub.
        for at in [4, 8, 12, 16] {
            code(&mut image, at, &[0xea000000 + (0x100 - at as u32 - 8) / 4]);
        }
        code(&mut image, 0x100, &[0xe321f0d3, SVC]); // MSR CPSR_c,#SVC|I|F
        let mut cpu = State::default();
        cpu.r[7] = RESULT_CALL;
        Self {
            image,
            cpu,
            sys: System::initial(),
        }
    }

    fn paged(words: &[u32]) -> Self {
        let mut case = Self::bare(words);
        case.sys.cp.c1 |= 1;
        case.sys.cp.ttbr = 0x4000;
        case.sys.cp.domains = 5;
        code(&mut case.image, 0x4000, &[0xc12]); // low 1 MiB, user RW
        code(&mut case.image, 0x5000, &[0x8031]); // domain 1, coarse
        case.cpu.r[1] = USER;
        case
    }

    fn oracle(&self) -> Expected {
        let mut e = Expected::supervisor(&self.image);
        e.cpu = self.cpu;
        e.system = Some(self.sys);
        e
    }

    fn machine(&self, backend: Backend, variant: Variant) -> Machine<'_> {
        self.with_policy(backend, variant, shadow::DEFAULT)
    }

    fn with_policy(&self, backend: Backend, variant: Variant, paging: Policy) -> Machine<'_> {
        let mut m = Machine::supervisor_with(&self.image, backend, variant.plan(), paging).unwrap();
        let ctx = context(&mut m.vm);
        ctx.cpu = self.cpu;
        ctx.sys = self.sys;
        m
    }

    fn check(&self, want: Stop) -> Expected {
        let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
        let mut last = None;
        for (backend, paging) in [
            (Backend::Shadow, Policy::Single),
            (Backend::Shadow, Policy::Retained),
            (Backend::Shadow, Policy::Large),
            (Backend::Tlb256, Policy::Single),
        ] {
            for variant in [VARIANTS[1], VARIANTS[4]] {
                let mut e = self.oracle();
                let mut stepper = self.with_policy(backend, variant, paging);
                let mut stop = None;
                for _ in 0..512 {
                    let pc = e.pc;
                    stop = e.step(&self.image.permissions);
                    let got = stepper.step().unwrap();
                    assert_eq!(got, stop, "{backend:?} {} at {pc:#x}", variant.name);
                    compare(&mut stepper.vm, &e, pc);
                    assert_eq!(
                        context(&mut stepper.vm).sys,
                        e.system.unwrap(),
                        "banks and CP15 after {pc:#x}"
                    );
                    if stop.is_some() {
                        break;
                    }
                }
                assert_eq!(stop, Some(want), "last PC {:#x}", e.pc);
                drop(stepper);
                let mut cached = self.with_policy(backend, variant, paging);
                assert_eq!(cached.execute(BLOCK_WORDS).unwrap(), want);
                compare(&mut cached.vm, &e, e.pc);
                assert_eq!(context(&mut cached.vm).sys, e.system.unwrap());
                assert_eq!(
                    cached.returns,
                    cached.translations + 1,
                    "unexpected WHP exit"
                );
                last = Some(e);
            }
        }
        last.unwrap()
    }
}

#[test]
fn supervisor_elf_in_interpreter() {
    let case = Case::fixture();
    let mut e = Expected::supervisor(&case.image);
    let mut aborts = 0;
    let stop = (0..512).find_map(|_| {
        let stop = e.step(&case.image.permissions);
        if e.pc == 16 {
            aborts += 1;
            let sys = e.system.unwrap();
            assert_eq!(
                (sys.cp.dfsr, sys.cp.far, e.cpu.r[14]),
                (31, USER + 0x1400, USER + 12)
            );
        }
        stop
    });
    assert_eq!((stop, aborts), (Some(RESULT), 1));
    assert_eq!(e.cpu.r[4], 2);
    assert_eq!(e.system.unwrap().mode(), arm::SVC);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn supervisor_elf_lockstep_and_cached() {
    Case::fixture().check(RESULT);
}

// Use the same bytes but independent decoders for every walk.
fn both(ram: &[u32], sys: &System, va: u32, store: bool) -> Result<mmu::Mapping, u32> {
    // SAFETY: all bytes of these initialized words are readable, and the
    // Windows x64 host stores them little endian.
    let bytes = unsafe { std::slice::from_raw_parts(ram.as_ptr().cast(), size_of_val(ram)) };
    let got = mmu::walk(ram, sys, va, store);
    assert_eq!(
        got.map(|m| m.pa),
        translate(bytes, sys, va, store),
        "{va:#x} {sys:?}"
    );
    got
}

#[test]
fn all_formats_subpages_and_external_aborts() {
    let mut ram = vec![0u32; RAM_SIZE / 4];
    let mut sys = System::initial();
    assert_eq!(both(&ram, &sys, RAM_SIZE as u32, false), Err(8));
    sys.control = arm::USR;
    sys.cp.c1 |= 1;
    sys.cp.domains = 5;
    let root = (USER >> 20) as usize;
    assert_eq!(both(&ram, &sys, USER, false), Err(5));
    ram[root] = 0x100c32;
    assert_eq!(both(&ram, &sys, USER + 0xabcde, true).unwrap().pa, 0x1abcde);
    ram[root] = 0x400c32;
    assert_eq!(both(&ram, &sys, USER, false), Err(8));
    for fine in [false, true] {
        let table = 0x8000 / 4;
        let stride = if fine { 1024 } else { 4096 };
        ram[root] = if fine { 0x8033 } else { 0x8031 };
        ram[table..table + 1024].fill(0);
        assert_eq!(both(&ram, &sys, USER, false), Err(0x17));
        for (kind, size) in [(1, 65536), (2, 4096)] {
            // APs 3, 2, 1, 0 from low to high.
            ram[table..table + size / stride].fill(0x20000 | 0x1b0 | kind);
            for quarter in 0..4 {
                let off = quarter * size / 4 + 37;
                let va = USER + off as u32;
                let read = both(&ram, &sys, va, false);
                let write = both(&ram, &sys, va, true);
                if quarter < 2 {
                    let hit = read.unwrap();
                    assert_eq!(hit.pa, 0x20000 + off);
                    assert_eq!(hit.writable, quarter == 0);
                    assert_eq!(mmu::whole_page(&ram, &sys, va, hit), kind == 1);
                } else {
                    assert_eq!(read, Err(0x1f));
                }
                assert_eq!(write.is_ok(), quarter == 0);
            }
        }
        ram[table..table + 4].copy_from_slice(&[0x20033, 0x21033, 0x20833, 0x20c33]);
        let hit = both(&ram, &sys, USER, false);
        if fine {
            assert!(!mmu::whole_page(&ram, &sys, USER, hit.unwrap()));
            assert_eq!(both(&ram, &sys, USER + 1024, false).unwrap().pa, 0x21000);
            ram[table + 1] = 0x20433;
            assert!(mmu::whole_page(&ram, &sys, USER, hit.unwrap()));
        } else {
            assert_eq!(hit, Err(0x17));
        }
    }
    ram[root] = 0x400031;
    assert_eq!(both(&ram, &sys, USER, false), Err(0x1e));
    sys.cp.ttbr = 0x400000;
    assert_eq!(both(&ram, &sys, USER, false), Err(12));
}

#[test]
fn domains_access_permissions_and_protection_bits() {
    let mut ram = vec![0u32; RAM_SIZE / 4];
    let mut sys = System::initial();
    for access in 0..4 {
        sys.cp.domains = access << 30;
        for ap in 0..4 {
            for sr in 0..4 {
                sys.cp.c1 = 0x7b | sr << 8;
                for mode in [arm::USR, arm::SYS] {
                    sys.control = mode;
                    for store in [true, false] {
                        for page in [true, false] {
                            ram[0] = if page { 0x81f1 } else { 0x1f2 | ap << 10 };
                            ram[0x8000 / 4] = 0x30002 | ap << 4;
                            let got = both(&ram, &sys, 0, store);
                            match access {
                                0 | 2 => assert_eq!(got, Err(if page { 0xfb } else { 0xf9 })),
                                3 => assert!(got.unwrap().writable),
                                _ => {
                                    let ok = match ap {
                                        0 => !store && (sr == 2 || sr == 1 && mode == arm::SYS),
                                        1 => mode == arm::SYS,
                                        2 => !store || mode == arm::SYS,
                                        _ => true,
                                    };
                                    if ok {
                                        assert!(got.is_ok());
                                    } else {
                                        assert_eq!(got, Err(if page { 0xff } else { 0xfd }));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn bank_switches_psr_masks_and_predication() {
    let mut case = Case::bare(&[
        0xe321_f0d1, // FIQ
        0xe3a0_8009,
        0xe3a0_d00a,
        0xe3a0_e00b,
        0xe16f_f001, // MSR SPSR_fsxc,r1
        0xe321_f0d2, // IRQ
        0xe3a0_d00c,
        0xe3a0_e00d,
        0xe321_f0df, // SYS
        0xe3a0_d00e,
        0xe3a0_e00f,
        0xe321_f0d1, // FIQ
        0xe14f_3000, // MRS r3,SPSR
        0xe1a0_4008, // MOV r4,r8
        0xe321_f0d3, // SVC
        0xe128_f001, // MSR CPSR_f,r1
        0xe10f_2000, // MRS r2,CPSR
        0x0e03_1f10, // MCREQ p15,... skipped
        0xee10_0f10, // MIDR
        SVC,
    ]);
    case.cpu.r[1] = 0xa80000d0;
    case.cpu.r[8] = 7;
    case.cpu.r[13] = 13;
    let e = case.check(Stop::Result(0x41069265));
    assert_eq!(
        (e.cpu.r[2], e.cpu.r[3], e.cpu.r[4]),
        (0xa80000d3, 0xa80000d0, 9)
    );
    assert_eq!((e.cpu.r[8], e.cpu.r[13]), (7, 13));
    let sys = e.system.unwrap();
    assert_eq!(sys.cp.domains, 0);
    assert_eq!(sys.sp_lr[..3], [[14, 15], [10, 11], [12, 13]]);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn nested_undefined_and_data_abort_return_to_thumb_user() {
    let mut case = Case::bare(&[0xee10_0f10, 0xe12f_ff11]); // MRC in User mode, BX r1
    case.sys.control = arm::USR;
    case.cpu.q = 1;
    case.cpu.r[1] = 0x2001;
    case.cpu.r[2] = 0x400001;
    case.cpu.r[14] = 0x99;
    // UND attempts a misaligned read. ABT skips it and returns to UND.
    code(&mut case.image, 16, &[0xe25e_f004]);
    halves(&mut case.image, 0x2000, &[0x202a, 0xdf01, 0x3001, 0xdf00]);
    // First Thumb SVC returns, second reports 43. Restore saved flags.
    code(&mut case.image, 8, &[0xea00007c]); // B 0x200
    // Put the UND return away from the SVC vector.
    code(&mut case.image, 4, &[0xea0000bd]); // B 0x300
    code(&mut case.image, 0x300, &[0xe592_0000, 0xe1b0_f00e]);
    code(&mut case.image, 0x200, &[0xe350002a, 0x01b0f00e, SVC]);
    let e = case.check(RESULT);
    let sys = e.system.unwrap();
    assert_eq!((sys.cp.far, sys.cp.dfsr), (0x400001, 1));
    assert_eq!(sys.saved[5], 0x08000010);
    assert_eq!(sys.saved[4], 0x0800009b);
    assert_eq!(sys.saved[3], 0x08000030);
    assert_eq!(sys.sp_lr[0][1], 0x99);
    assert_eq!(e.cpu.r[14], 0x2008);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn fault_after_loading_the_base_and_partial_stores() {
    let mut case = Case::paged(&[0xe8910007]); // LDMIA r1,{r0,r1,r2}
    case.sys.control = arm::USR;
    case.cpu.r[1] += 1016;
    code(&mut case.image, 0x8000, &[0x10572]);
    code(&mut case.image, 0x103f8, &[43, 88, 99]);
    let e = case.check(RESULT);
    assert_eq!(e.cpu.r[1], USER + 1016);
    assert_eq!(e.cpu.r[2], 0);
    let sys = e.system.unwrap();
    assert_eq!((sys.cp.far, sys.cp.dfsr), (USER + 1024, 0x1f));
    // A read-only neighbor must also deny stores after an allowed write.
    code(&mut case.image, 0x8000, &[0x105b2]);
    code(&mut case.image, 0x1000, &[0xe8a1000d]); // STMIA r1!,{r0,r2,r3}
    case.cpu.r[0] = 17;
    case.cpu.r[2] = 23;
    let e = case.check(Stop::Result(17));
    assert_eq!(e.cpu.r[1], USER + 1016);
    assert_eq!(
        &e.ram[0x103f8..0x10404],
        &[17, 0, 0, 0, 23, 0, 0, 0, 99, 0, 0, 0]
    );
    assert_eq!(e.system.unwrap().cp.dfsr, 0x1f);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn discontiguous_tiny_pages_and_split_thumb_calls() {
    let mut case = Case::paged(&[
        0xe5c1_2000, // STRB r2,[r1]
        0xe5d1_3400, // LDRB r3,[r1,#1024]
        0xe12f_ff14, // BX r4
    ]);
    code(&mut case.image, 0x5000, &[0x8033]);
    code(&mut case.image, 0x8000, &[0x10033, 0x12033]);
    case.cpu.r[2] = 99;
    case.cpu.r[4] = USER + 1023;
    halves(&mut case.image, 0x103fe, &[0xf000]);
    halves(&mut case.image, 0x12000, &[0xf801, 0x2000, 0x202b, 0xdf00]);
    let e = case.check(RESULT);
    assert_eq!(
        (e.cpu.r[3], e.cpu.r[14], e.ram[0x10000]),
        (1, USER + 1027, 99)
    );
    // Deny the suffix. No side effect on user LR or data FAR.
    case.sys.control = arm::USR;
    case.sys.cp.far = 111;
    case.cpu.r[14] = 0x123;
    code(&mut case.image, 0x1000, &[0xe12fff14]);
    code(&mut case.image, 0x8004, &[0x12013]);
    let e = case.check(Stop::Result(0));
    let sys = e.system.unwrap();
    assert_eq!((sys.cp.ifsr, sys.cp.far), (31, 111));
    assert_eq!((sys.sp_lr[0][1], sys.sp_lr[4][1]), (0x123, USER + 1026));
    assert_eq!(sys.saved[4], 0x30);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn remap_code_and_revoke_warm_data_without_switching_modes() {
    let mut case = Case::paged(&[
        0xe12fff31, // BLX r1
        0xe5823000, // STR r3,[r2]
        0xee081f37, // invalidate TLB by MVA
        0xe12fff31, 0xe5914000, // cache a data read
        0xee035f10, // replace domain access control
        0xe5914000, // now denied
        0xe3a00000, SVC,
    ]);
    case.cpu.r[2] = 0x8000;
    case.cpu.r[3] = 0x11ff2;
    case.cpu.r[5] = 1;
    code(&mut case.image, 0x8000, &[0x10ff2]);
    code(&mut case.image, 0x10000, &[0xe3a0002a, 0xe12fff1e]);
    code(&mut case.image, 0x11000, &[0xe2800001, 0xe12fff1e]);
    let e = case.check(RESULT);
    let cp = e.system.unwrap().cp;
    assert_eq!((e.cpu.r[4], cp.far, cp.dfsr), (0xe2800001, USER, 0x1b));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn high_vectors_failed_fetch_and_wrapping_pc() {
    let mut case = Case::paged(&[0xe12fff11]); // BX r1
    case.sys.cp.c1 |= 8192;
    case.sys.cp.far = 0x123;
    code(&mut case.image, 0x7ffc, &[0xc12]);
    code(&mut case.image, 0xf000c, &[0xe321f0d3, SVC]);
    let e = case.check(Stop::Result(0));
    let sys = e.system.unwrap();
    assert_eq!(
        (sys.cp.ifsr, sys.cp.far, sys.sp_lr[4][1]),
        (0x17, 0x123, USER + 4)
    );
    assert_eq!(e.pc, 0xffff0010);
    case.cpu.r[1] = 0xfffffffc;
    code(&mut case.image, 0xffffc, &[0xe3a0002b]);
    code(&mut case.image, 0, &[SVC]);
    let e = case.check(RESULT);
    assert_eq!(e.pc, 0);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn inaccessible_vectors_spend_budget_inside_whp() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let mut case = Case::paged(&[]);
    code(&mut case.image, 0x4000, &[0]);
    for backend in BACKENDS {
        for variant in [VARIANTS[1], VARIANTS[4]] {
            let mut m = case.machine(backend, variant);
            m.vm.context().left = 7;
            assert_eq!(m.execute(BLOCK_WORDS).unwrap(), Stop::Budget);
            assert_eq!((m.translations, m.returns), (0, 1));
            let ctx = context(&mut m.vm);
            assert_eq!(
                (ctx.exec.left, ctx.exec.key, ctx.cpu.r[14], ctx.sys.cp.ifsr),
                (0, 12, 16, 5)
            );
            assert_eq!(ctx.sys.saved[4], 0xd7);
        }
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn returning_to_user_revokes_privileged_code_and_data() {
    // Warm the translation at USER, then return to the exact same PC in
    // User mode. Its section is accessible only in privileged modes.
    let mut case = Case::paged(&[
        0xe12fff31, // BLX r1
        0xe1a0e001, // MOV lr,r1
        0xe36ff010, // MSR SPSR_fsxc,#USR
        0xe1b0f00e, // MOVS pc,lr
    ]);
    code(&mut case.image, 0x5000, &[0x100432]);
    code(&mut case.image, 0x100000, &[0xe280002b, 0xe12fff1e]);
    let e = case.check(RESULT);
    let sys = e.system.unwrap();
    assert_eq!(sys.cp.ifsr, 0x1d);
    assert_eq!(sys.saved[4], arm::USR);

    // Warm a privileged data translation, then load it from user code.
    code(
        &mut case.image,
        0x1000,
        &[0xe5910000, 0xe321f010, 0xe5910000, 0xe3a00000, SVC],
    );
    code(&mut case.image, 0x100000, &[43]);
    let e = case.check(RESULT);
    let sys = e.system.unwrap();
    assert_eq!((sys.cp.dfsr, sys.cp.far), (0x1d, USER));
    assert_eq!(sys.saved[4], arm::USR);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn ttbr_switch_changes_the_very_next_instruction() {
    let mut case = Case::paged(&[
        0xe5912000, // LDR r2,[r1]
        0xee023f10, // MCR p15,0,r3,c2,c0,0
        0xe3a00000, SVC,
    ]);
    case.cpu.r[3] = 0xc001; // low TTBR bits are ignored
    code(&mut case.image, 0x5000, &[0x200c32]);
    code(&mut case.image, 0xc000, &[0x100c12]);
    code(&mut case.image, 0xd000, &[0x300c32]);
    code(&mut case.image, 0x101008, &[0xe5910000, 0xe0800002, SVC]);
    code(&mut case.image, 0x200000, &[40]);
    code(&mut case.image, 0x300000, &[3]);
    let e = case.check(RESULT);
    assert_eq!(e.system.unwrap().cp.ttbr, 0xc000);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn uniform_pages_are_cached_and_checked_accesses_are_not() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    // Three accesses, including a store after a load. The second page's
    // AP=0 neighbor is inaccessible even to privileged code.
    let mut case = Case::paged(&[0xe5910000, 0xe5810000, 0xe5910000, SVC]);
    code(&mut case.image, 0x10000, &[43]);
    for backend in BACKENDS {
        for (desc, refills) in [(0x10ff2, 1), (0x10f32, 3)] {
            code(&mut case.image, 0x8000, &[desc]);
            let mut m = case.machine(backend, VARIANTS[4]);
            assert_eq!(m.execute(BLOCK_WORDS).unwrap(), RESULT);
            assert_eq!(m.vm.context().refills, refills);
        }
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn thumb_data_abort_retries_exactly_once() {
    let mut case = Case::bare(&[0xe12fff13]); // BX r3
    case.sys.control = arm::USR;
    case.cpu.r[1] = 0x3001;
    case.cpu.r[3] = 0x2001;
    halves(&mut case.image, 0x2000, &[0x6808, 0x3001, 0xdf00]); // LDR r0,[r1] / ADDS / SVC
    code(&mut case.image, 0x3000, &[42]);
    code(&mut case.image, 16, &[0xe2411001, 0xe25ef008]); // SUB r1,#1 / SUBS pc,lr,#8
    let e = case.check(RESULT);
    let sys = e.system.unwrap();
    assert_eq!(
        (sys.cp.dfsr, sys.cp.far, sys.sp_lr[4][1]),
        (1, 0x3001, 0x2008)
    );
    assert_eq!(sys.saved[4], arm::USR | 32);
    assert_eq!(e.cpu.r[1], 0x3000);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn read_only_hits_deny_writeback_after_a_cached_loop() {
    let mut case = Case::paged(&[
        0xe5910000, // LDR r0,[r1]
        0xe2522001, // SUBS r2,r2,#1
        0x1afffffc, // BNE back to the load
        0xe4813004, // STR r3,[r1],#4
        0xe3a00000, SVC,
    ]);
    case.sys.control = arm::USR;
    case.cpu.r[2] = 5;
    case.cpu.r[3] = 99;
    code(&mut case.image, 0x8000, &[0x10aa2]); // user read-only throughout
    code(&mut case.image, 0x10000, &[43]);
    let e = case.check(RESULT);
    let sys = e.system.unwrap();
    assert_eq!((e.cpu.r[1], e.cpu.r[2], e.ram[0x10000]), (USER, 0, 43));
    assert_eq!((sys.cp.dfsr, sys.cp.far), (0x1f, USER));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn supervisor_cp15_readback_and_illegal_operations() {
    let mut case = Case::bare(&[
        0xee011f10, // write c1 with alignment checks cleared
        0xee112f10, // read c1
        0xee053f10, // write DFSR
        0xee053f30, // write IFSR
        0xee063f10, // write FAR
        0xee154f10, // read DFSR
        0xee155f30, // read IFSR
        0xee166f10, // read FAR
        0xee180f17, // illegal read from c8
        0xe3a00000, SVC,
    ]);
    case.cpu.r[0] = 43;
    case.cpu.r[3] = 0xabcd1234;
    let e = case.check(RESULT);
    assert_eq!(
        (e.cpu.r[2], e.cpu.r[4], e.cpu.r[5], e.cpu.r[6]),
        (0x7a, 0x34, 0x34, 0xabcd1234)
    );
    assert_eq!(e.system.unwrap().sp_lr[5][1], 0x1024);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn arm926_cache_maintenance_and_kernel_irq_return() {
    let mut case = Case::bare(&[
        0xee10_1f30, // cache type
        0xee07_0f3a, // clean by MVA
        0xee17_ff7e, // test, clean and invalidate to NZCV
        0x1aff_fffd, // repeat until Z
        0xe16f_f002, // MSR SPSR_fsxc,r2
        0xe8dd_ffff, // LDMIA sp,{r0-r15}^ as used by __irq_svc
    ]);
    case.cpu.r[2] = 0xa800_00d3;
    case.cpu.r[13] = 0x2000;
    let mut frame = [0u32; 16];
    frame[0] = 43;
    frame[7] = RESULT_CALL;
    frame[13] = 0x3100;
    frame[14] = 0x1234;
    frame[15] = 0x1100;
    code(&mut case.image, 0x2000, &frame);
    code(&mut case.image, 0x1100, &[SVC]);
    let e = case.check(RESULT);
    assert_eq!(e.cpu.r, frame[..15]);
    assert_eq!((e.cpu.n, e.cpu.z, e.cpu.c, e.cpu.q), (1, 0, 1, 1));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn syscall_user_bank_transfers_and_idle() {
    for (mode, high) in [(arm::SVC, 9), (arm::FIQ, 27)] {
        let mut case = Case::bare(&[
            0xe948_6200, // STMDB r8,{r9,sp,lr}^
            0xe952_6300, // LDMDB r2,{r8,r9,sp,lr}^ (base in shared bank)
            0xe8c3_6300, // STMIA r3,{r8,r9,sp,lr}^
            0xee07_0f90, // wait for interrupt (no devices)
            0xe321_f0d3, // return to SVC
            0xe3a0_002b,
            SVC,
        ]);
        case.sys.control = mode | 0xc0;
        case.sys.high[1] = 27;
        case.sys.sp_lr[0] = [0xaaaa, 0xbbbb];
        case.cpu.r[8] = 0x200c;
        case.cpu.r[9] = 9;
        case.cpu.r[2] = 0x3010;
        case.cpu.r[3] = 0x4000;
        case.cpu.r[13] = 0x8888;
        code(&mut case.image, 0x3000, &[21, 22, 23, 24]);
        let e = case.check(RESULT);
        let data = |at| u32::from_le_bytes(e.ram[at..at + 4].try_into().unwrap());
        assert_eq!(
            [data(0x2000), data(0x2004), data(0x2008)],
            [high, 0xaaaa, 0xbbbb]
        );
        assert_eq!(&e.ram[0x3000..0x3010], &e.ram[0x4000..0x4010]);
        let sys = e.system.unwrap();
        assert_eq!(sys.sp_lr[0], [23, 24]);
        if mode == arm::FIQ {
            assert_eq!(sys.sp_lr[1][0], 0x8888);
            assert_eq!(&sys.high[..2], &[0x200c, 9]);
        } else {
            assert_eq!(e.cpu.r[13], 0x8888);
        }
    }
    // Linux restores a frame with the base itself in the list.
    let mut case = Case::bare(&[0xe952_6006, SVC]);
    case.cpu.r[0] = 43;
    case.cpu.r[2] = 0x3010;
    code(&mut case.image, 0x3000, &[1, 2, 13, 14]);
    let e = case.check(RESULT);
    assert_eq!(&e.cpu.r[1..3], &[1, 2]);
    assert_eq!(e.system.unwrap().sp_lr[0], [13, 14]);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn partial_user_bank_load_and_illegal_modes() {
    // LDMIA r1,{r1,sp,lr}^ crosses a permission boundary after loading
    // User SP. Preserve that load and restore the active base on abort.
    let mut case = Case::paged(&[0xe8d1_6002, SVC]);
    case.cpu.r[0] = 43;
    case.cpu.r[1] = USER + 1016;
    case.cpu.r[13] = 0x2000;
    code(&mut case.image, 0x8000, &[0x10032]);
    code(&mut case.image, 0x103f8, &[34, 35, 36]);
    let e = case.check(RESULT);
    let sys = e.system.unwrap();
    assert_eq!(sys.sp_lr[0], [35, 0]);
    assert_eq!(
        (sys.cp.far, e.cpu.r[1], e.cpu.r[13]),
        (USER + 1024, USER + 1016, 0x2000)
    );

    for mode in [arm::USR, arm::SYS] {
        let mut case = Case::bare(&[0xe8c1_6000, 0xe3a0_0000, SVC]);
        case.sys.control = mode;
        case.cpu.r[0] = 43;
        case.cpu.r[1] = 0x2000;
        case.cpu.r[13] = 73;
        let e = case.check(RESULT);
        assert_eq!(e.system.unwrap().saved[5], mode);
        assert_eq!(e.ram[0x2000], 0);
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn user_access_never_reuses_privileged_permissions() {
    // Warm an ordinary writable entry before a user-denied transfer.
    for (desc, instruction) in [(0x432, 0xe4b1_2004), (0x832, 0xe4e1_3001)] {
        let mut case = Case::paged(&[0xe581_0000, instruction, 0xe3a0_0000, SVC]);
        case.cpu.r[0] = 43;
        code(&mut case.image, 0x5000, &[desc | 0x100000]);
        let e = case.check(RESULT);
        assert_eq!((e.cpu.r[1], e.cpu.r[2], e.ram[0x100000]), (USER, 0, 43));
        let cp = e.system.unwrap().cp;
        assert_eq!((cp.far, cp.dfsr), (USER, 0x1d));
    }
    let mut case = Case::paged(&[
        0x04a1_2004, // skipped
        0xe4a1_2004, // STRT r2,[r1],#4
        0xe4e1_3001, // STRBT r3,[r1],#1
        0xe471_4001, // LDRBT r4,[r1],#-1
        0xe671_5006, // LDRBT r5,[r1],-r6
        0xe4b1_0000, // LDRT r0,[r1],#0
        SVC,
    ]);
    case.cpu.r[2..4].copy_from_slice(&[43, 0x1ff]);
    case.cpu.r[6] = 4;
    code(&mut case.image, 0x5000, &[0x100c32]);
    let e = case.check(RESULT);
    assert_eq!((e.cpu.r[1], e.cpu.r[4], e.cpu.r[5]), (USER, 0, 255));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn swap_checks_permissions_and_alignment_before_committing() {
    let mut case = Case::paged(&[
        0xe101_3092, // SWP r3,r2,[r1]
        0xe141_0090, // SWPB r0,r0,[r1]
        SVC,
    ]);
    case.cpu.r[0] = 0xab;
    case.cpu.r[2] = 0x1234002b;
    code(&mut case.image, 0x5000, &[0x100c32]);
    code(&mut case.image, 0x100000, &[17]);
    let e = case.check(RESULT);
    assert_eq!(e.cpu.r[3], 17);
    assert_eq!(&e.ram[0x100000..0x100004], &0x123400abu32.to_le_bytes());
    case.cpu.r[0] = 43;
    case.sys.control = arm::USR;
    code(&mut case.image, 0x5000, &[0x100832]);
    for (offset, fsr) in [(0, 0x1d), (1, 1)] {
        case.cpu.r[1] = USER + offset;
        let e = case.check(RESULT);
        assert_eq!((e.cpu.r[3], e.ram[0x100000]), (0, 17));
        assert_eq!(e.system.unwrap().cp.dfsr, fsr);
    }
}
