//! Exercise the Linux dispatcher without requiring a Linux image.
use super::*;
use crate::linux::sbi;

const VECTOR: u32 = 0x2000;
const ECALL: u32 = 0x73;
const SRET: u32 = 0x1020_0073;
const SPIN: u32 = 0x0000_006f;

fn platform(main: &[u32], handler: &[u32]) -> Reference {
    let mut image = Image::bare(CODE_VA);
    map_code(&mut image, CODE_VA, main);
    map_code(&mut image, VECTOR, handler);
    let mut r = Reference::new(&image);
    r.cpu.linux_ram = RAM_SIZE as u32;
    r.cpu.deadline = u64::MAX;
    r.cpu.stvec = VECTOR;
    r.cpu.vector_set = 1;
    r
}

fn machine(r: &Reference, backend: Backend) -> Machine {
    Machine::linux(backend, r.cpu, |ram| {
        ram.copy_from_slice(object::pod::bytes_of_slice(&r.ram))
    })
    .unwrap()
}

// Every instruction in these tests ends a block. Compare both the
// single-step path and uninterrupted dispatch to the same reference.
fn lockstep(initial: Reference, n: usize) -> Cpu {
    let mut result = initial.cpu;
    for backend in Backend::ALL {
        let mut r = initial.clone();
        let mut vm = machine(&r, backend);
        for step in 0..n {
            assert_eq!(r.step(), None);
            vm.cpu().blocks_left = 1;
            vm.redispatch().unwrap();
            loop {
                match vm.enter().unwrap() {
                    TRANSLATE => vm.translation_miss(true).unwrap(),
                    SBI => {
                        assert_eq!(
                            sbi::call(vm.cpu(), &mut [], &mut sbi::Console::default()),
                            sbi::Action::Resume
                        );
                        vm.redispatch().unwrap();
                    }
                    TIMER_ENABLED => vm.redispatch().unwrap(),
                    BUDGET => break,
                    port => panic!("unexpected port {port:#x}"),
                }
            }
            let cpu = *vm.cpu();
            assert_eq!(cpu.idle_ticks, r.cpu.idle_ticks);
            assert_eq!(cpu.timer_interrupts, r.cpu.timer_interrupts);
            assert_eq!(cpu.external_interrupts, r.cpu.external_interrupts);
            compare(&r, &cpu, vm.ram())
                .unwrap_or_else(|e| panic!("{} step {step}: {e}", backend.name()));
        }
        result = r.cpu;
    }
    result
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn timer_interrupts_in_cached_loop() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let main = [
        ECALL,       // set_timer(128)
        0x1001_6073, // csrsi sstatus,2
        0x1042_a073, // csrs sie,x5
        SPIN,
    ];
    let handler = [
        0x1420_2373, // csrr x6,scause
        0x1410_23f3, // csrr x7,sepc
        0x1440_2473, // csrr x8,sip
        0x1404_9573, // csrrw a0,sscratch,x9
        ECALL,       // schedule 256, then 384
        SRET,
    ];
    let fixture = || {
        let mut r = platform(&main, &handler);
        r.cpu.x[5] = 32;
        r.cpu.x[9] = 384;
        r.cpu.x[10] = 128;
        r.cpu.x[17] = sbi::TIME;
        r.cpu.sscratch = 256;
        r.cpu.blocks_left = 300;
        r
    };
    let expected = lockstep(fixture(), 300);
    assert_eq!(&expected.x[6..9], &[0x8000_0005, CODE_VA + 12, 32]);
    assert_eq!(
        (expected.pc, expected.time, expected.deadline),
        (CODE_VA + 12, 300, 384)
    );
    for backend in Backend::ALL {
        let mut vm = machine(&fixture(), backend);
        for (base, count) in [(CODE_VA, main.len()), (VECTOR, handler.len())] {
            for i in 0..count {
                vm.translate(base + 4 * i as u32, false).unwrap();
            }
        }
        // No translation, polling exit or budget refill can drive delivery.
        for (port, tick) in [
            (SBI, 1),
            (TIMER_ENABLED, 3),
            (SBI, 133),
            (SBI, 261),
            (BUDGET, 300),
        ] {
            assert_eq!(vm.enter().unwrap(), port);
            assert_eq!(vm.cpu().time, tick);
            if port == SBI {
                assert_eq!(
                    sbi::call(vm.cpu(), &mut [], &mut sbi::Console::default()),
                    sbi::Action::Resume
                );
            }
            vm.redispatch().unwrap();
        }
        assert_eq!(vm.cpu().guest_state(), expected.guest_state());
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn wfi_skips_only_until_a_locally_enabled_timer() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    const WFI: u32 = 0x1050_0073;
    let mut r = platform(&[WFI, 0x1001_6073, SPIN], &[ECALL, SRET]);
    r.cpu.sie = STIE;
    r.cpu.deadline = 100;
    r.cpu.x[10..12].fill(u32::MAX);
    r.cpu.x[17] = sbi::TIME;
    // Global masking postpones the trap but still lets WFI wake.
    let c = lockstep(r.clone(), 3);
    assert_eq!((c.time, c.idle_ticks, c.timer_interrupts), (102, 99, 1));
    assert_eq!((c.sepc, c.deadline), (CODE_VA + 8, u64::MAX));
    r.cpu.sstatus = SIE;
    let c = lockstep(r.clone(), 2);
    assert_eq!((c.sepc, c.time, c.timer_interrupts), (CODE_VA + 4, 101, 1));

    r.cpu.sstatus = 0;
    for (enable, deadline) in [(0, 100), (STIE, u64::MAX), (STIE, 0)] {
        r.cpu.sie = enable;
        r.cpu.deadline = deadline;
        let c = lockstep(r.clone(), 1);
        assert_eq!((c.pc, c.time, c.idle_ticks), (CODE_VA + 4, 1, 0));
    }
    r.cpu.user = 1;
    r.cpu.sie = 0;
    let c = lockstep(r, 1);
    assert_eq!((c.scause, c.stval, c.idle_ticks), (2, WFI, 0));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn timer_masks_rollover_and_user_return() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let mut r = platform(
        &[
            0xc810_2373, // timeh
            0xc010_23f3, // time
            0xc810_2473, // timeh
            0x1050_0073, // WFI with pending but globally masked timer
            0x1001_6073, // enable SIE
            SPIN,
        ],
        &[ECALL, SRET],
    );
    r.cpu.time = u32::MAX as u64 - 1;
    r.cpu.deadline = 1 << 32;
    r.cpu.sie = STIE;
    r.cpu.x[10..12].fill(u32::MAX);
    r.cpu.x[17] = sbi::TIME;
    let c = lockstep(r, 10);
    assert_eq!(&c.x[6..9], &[0, 0, 1]);
    assert_eq!((c.sepc, c.sip(), c.deadline), (CODE_VA + 20, 0, u64::MAX));

    let mut r = platform(&[0xc010_2373, SPIN], &[0x1042_b073, SRET]); // csrc sie,x5
    r.cpu.user = 1;
    r.cpu.sie = STIE;
    r.cpu.scounteren = TM;
    r.cpu.x[5] = STIE;
    r.cpu.deadline = 0;
    r.cpu.reservation = 5;
    let c = lockstep(r, 5);
    assert_eq!((c.user, c.sepc, c.sie, c.sip()), (1, CODE_VA, 0, STIE));
    assert_eq!((c.x[6], c.reservation, c.scause), (3, 0, 0x8000_0005));

    // SRET unmasks a pending interrupt before the resumed instruction.
    let mut r = platform(&[SRET, SPIN], &[0x1042_b073, SRET]);
    r.cpu.sepc = CODE_VA + 4;
    r.cpu.sstatus = SPIE | SPP;
    r.cpu.sie = STIE;
    r.cpu.x[5] = STIE;
    r.cpu.deadline = 0;
    let c = lockstep(r, 2);
    assert_eq!(
        (c.sepc, c.pc, c.scause),
        (CODE_VA + 4, VECTOR + 4, 0x8000_0005)
    );
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn external_priority_masking_and_wfi() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    const WFI: u32 = 0x1050_0073;
    let mut r = platform(
        &[WFI, 0x1001_6073, SPIN],
        &[0x1420_2373, 0x1440_23f3, 0x1042_b073, SRET],
    );
    r.cpu.external_pending = SEIE;
    r.cpu.sie = STIE | SEIE;
    r.cpu.x[5] = SEIE;
    r.cpu.deadline = 100;
    let c = lockstep(r.clone(), 4);
    // The pending external source wakes WFI despite global masking, without
    // skipping to the timer deadline. Enabling SIE delivers it immediately.
    assert_eq!((c.time, c.idle_ticks, c.sepc), (4, 0, CODE_VA + 8));
    assert_eq!((c.x[6], c.x[7]), (0x8000_0009, SEIE));

    r.cpu.sie = STIE;
    let c = lockstep(r.clone(), 1);
    assert_eq!((c.time, c.idle_ticks), (100, 99));
    r.cpu.sie |= SEIE;
    r.cpu.sstatus = SIE;
    r.cpu.deadline = 0;
    let c = lockstep(r.clone(), 2);
    assert_eq!((c.x[6], c.x[7]), (0x8000_0009, SEIE | STIE));
    let c = lockstep(r.clone(), 5);
    assert_eq!(
        (c.external_interrupts, c.timer_interrupts, c.x[6]),
        (1, 1, 0x8000_0005)
    );
    r.cpu.user = 1;
    r.cpu.sstatus = 0;
    let c = lockstep(r, 1);
    assert_eq!((c.user, c.sepc, c.x[6]), (0, CODE_VA, 0x8000_0009));
}

fn run_mmio(r: &Reference, backend: Backend) -> (Cpu, u64) {
    use crate::linux::devices::{Devices, scratch};
    let mut devices = Devices::default();
    let mut disk = scratch();
    let mut vm = machine(r, backend);
    loop {
        match vm.enter().unwrap() {
            TRANSLATE => vm.translation_miss(false).unwrap(),
            MMIO => {
                let mut cpu = *vm.cpu();
                devices
                    .complete(
                        &mut cpu,
                        object::pod::bytes_of_slice_mut(vm.ram()),
                        &mut disk,
                    )
                    .unwrap();
                *vm.cpu() = cpu;
                vm.redispatch().unwrap();
            }
            SBI => return (*vm.cpu(), devices.counts.mmio),
            port => panic!("unexpected exit {port:#x}"),
        }
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn mmio_restarts_once_on_cached_paths_and_remaps_to_ram() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    for paging in [false, true] {
        let mut r = platform(
            &[
                0x0011_8193, // addi x3,x3,1
                0x0020_a023, // sw x2,0(x1) -> PLIC priority
                0x0000_a003, // lw x0,0(x1), still a device transaction
                0x0000_a303, // lw x6,0(x1)
                0xfe81_98e3, // bne x3,x8,-16
                0x0052_2023, // sw x5,0(x4), remap device VA to RAM
                0x1200_0073, // sfence.vma
                0x0000_a383, // lw x7,0(x1)
                ECALL,
            ],
            &[ECALL],
        );
        r.cpu.devices = 1;
        r.cpu.x[1] = PLIC + 4;
        r.cpu.x[2] = 7;
        r.cpu.x[4] = 0x3400;
        r.cpu.x[5] = 7;
        r.cpu.x[8] = 3;
        r.ram[1] = 42;
        r.cpu.blocks_left = 100;
        if paging {
            r.cpu.satp = 0x8000_0003;
            r.ram[0x3000 / 4] = 15;
            r.ram[0x3400 / 4] = (PLIC >> 2) | 7;
            r.cpu.x[1] = 0x4000_0004;
        }
        for backend in Backend::ALL {
            let (c, transactions) = run_mmio(&r, backend);
            assert_eq!(transactions, if paging { 9 } else { 10 });
            assert_eq!(
                (c.x[0], c.x[3], c.x[6], c.x[7]),
                (0, 3, 7, if paging { 42 } else { 7 })
            );
            assert_eq!(c.pc, CODE_VA + 36);
        }
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn mmio_permission_alignment_width_and_atomic_faults() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    for (word, address, cause) in [
        (0x0020_a023, 0x4000_0000, 15), // store through read-only mapping
        (0x0000_a303, 0x4000_0002, 4),  // misaligned LW
        (0x0000_c303, 0x4000_0000, 5),  // LBU on a word register
        (0x1000_a32f, 0x4000_0000, 5),  // LR.W
    ] {
        let mut r = platform(&[word], &[ECALL]);
        r.cpu.devices = 1;
        r.cpu.satp = 0x8000_0003;
        r.cpu.blocks_left = 8;
        r.cpu.x[1] = address;
        r.ram[0x3000 / 4] = 15;
        r.ram[0x3400 / 4] = (VIRTIO >> 2) | 3;
        for backend in Backend::ALL {
            let (c, n) = run_mmio(&r, backend);
            assert_eq!((n, c.sepc, c.scause, c.stval), (0, CODE_VA, cause, address));
        }
    }
}
