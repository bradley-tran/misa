use super::*;
use crate::{
    arm_system::{SVC, USR},
    machine::WHP,
};
use board::{TIMER, TIMER_LINE, UART, UART_LINE, VIC};

mod reboot;

fn machine(
    backend: Backend,
    plan: Plan,
    kernel: &[u8],
    dtb: &[u8],
    cache: CacheMode,
) -> Result<Machine<'static>, String> {
    super::machine(backend, plan, kernel, dtb, cache, None, shadow::DEFAULT)
}

#[test]
fn serial_markers_survive_buffer_boundaries() {
    let mut output = Output::default();
    for byte in b"Booting\r\nLinux version 6.12.123 (misa@builder)\r\n" {
        output.observe(&[*byte]).unwrap();
    }
    assert!(output.banner);
    output
        .observe(b"misa# echo Kernel panic - not syncing:\r\n")
        .unwrap();
    output.observe(b"Kernel pan").unwrap();
    assert!(output.observe(b"ic - not syncing").is_err());
}

#[test]
fn image_and_versatile_tree() {
    let mut image = [0u8; PAGE];
    assert!(validate(&image).is_err());
    image[..4].copy_from_slice(&0xe321_f0d3u32.to_le_bytes());
    image[4..8].copy_from_slice(&0xee10_9f10u32.to_le_bytes());
    assert!(validate(&image).is_ok());
    assert!(validate(&image[..8]).is_err());
    let tree = device_tree(false).unwrap();
    assert_eq!(&tree[..4], &0xd00d_feedu32.to_be_bytes());
    for field in [
        b"arm,versatile-pb\0".as_slice(),
        b"arm,versatile-vic\0",
        b"arm,sp804\0",
        b"arm,pl011\0",
        b"syscon-poweroff\0",
        b"earlycon=pl011,0x101f1000 console=ttyAMA0,115200 loglevel=8 sysctl.kernel.printk=5 rdinit=/ram-init\0",
        &1_000_000u32.to_be_bytes(),
        &RAM_BYTES.to_be_bytes(),
    ] {
        assert!(tree.windows(field.len()).any(|v| v == field));
    }
    for address in [VIC, TIMER, UART, board::SCTL] {
        let reg = [address.to_be_bytes(), 4096u32.to_be_bytes()].concat();
        assert!(tree.windows(reg.len()).any(|v| v == reg));
    }
    let disk = device_tree(true).unwrap();
    for field in [
        b"virtio,mmio\0".as_slice(),
        b"root=/dev/vda rootfstype=ext2 rw rootwait init=/init\0",
        &[VIRTIO.to_be_bytes(), 4096u32.to_be_bytes()].concat(),
    ] {
        assert!(disk.windows(field.len()).any(|v| v == field));
        assert!(!tree.windows(field.len()).any(|v| v == field));
    }
    assert!(!disk.windows(7).any(|v| v == b"rdinit="));
}

pub(super) fn board() -> board::Board {
    // SAFETY: mirrors the zeroed partition state. Board contains only integers.
    let mut b = unsafe { std::mem::zeroed::<board::Board>() };
    b.start();
    b
}

#[test]
fn masked_periodic_timer_rearms_and_requires_delivery_before_ack() {
    let mut b = board();
    assert_eq!(b.access(0, TIMER, 1, Some(10)), None);
    assert_eq!(b.access(0, TIMER, 4, Some(10)), Some(0));
    b.access(0, TIMER + 8, 4, Some(0xe2)).unwrap();
    b.ticks = 31; // one tick on the reference clock
    assert_eq!(b.access(0, TIMER + 4, 4, None), Some(9));
    b.access(0, board::SCTL, 4, Some(1 << 15)).unwrap();
    b.ticks = 43;
    assert_eq!(b.access(0, TIMER + 4, 4, None), Some(7));
    assert_eq!(b.access(0, VIC + 8, 4, None), Some(TIMER_LINE));
    assert_eq!(b.access(0, VIC, 4, None), Some(0));
    assert_eq!(b.deadline, u64::MAX);
    b.access(0, TIMER + 12, 4, Some(1)).unwrap();
    assert_eq!(b.acks, 0);
    b.access(0, VIC + 16, 4, Some(TIMER_LINE)).unwrap();
    assert_eq!(b.deadline, 50);
    for (i, tick) in [(1, 50), (2, 60)] {
        b.ticks = tick;
        b.irq(0x8000);
        assert_eq!(b.access(0, VIC, 4, None), Some(TIMER_LINE));
        b.access(0, VIC + 20, 4, Some(TIMER_LINE)).unwrap();
        b.access(0, TIMER + 12, 4, Some(1)).unwrap();
        b.access(0, TIMER + 12, 4, Some(1)).unwrap();
        assert_eq!(b.acks, i);
        assert_eq!(b.access(0, VIC + 8, 4, None), Some(0));
        b.access(0, VIC + 16, 4, Some(TIMER_LINE)).unwrap();
        assert_eq!(b.deadline, tick + 10);
    }
}

fn run_until_event(m: &mut Machine<'_>) -> u8 {
    loop {
        m.returns += 1;
        let port = m.vm.run().unwrap();
        if port != TRANSLATE {
            return port;
        }
        let key = m.vm.context().key;
        m.translate(key as u32, BLOCK_WORDS).unwrap();
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn masked_and_cached_loop_irq_save_banks_and_return() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let program: [u32; 8] = [
        0xe581_3000, // load timer
        0xe581_4008, // start one-shot
        0xe582_5010, // enable VIC source
        0xe256_6001, // SUBS r6,r6,#1
        0x1aff_fffd, // BNE wait, with IRQ masked
        0xe321_f053, // enable IRQ in SVC
        0xe280_0001, // ADD r0,r0,#1
        0xeaff_fffd, // cached loop
    ];
    let handler: [u32; 3] = [0xe288_8001, 0xe581_500c, 0xe25e_f004]; // count, clear, SUBS pc,lr,#4
    for backend in BACKENDS {
        for variant in [VARIANTS[1], VARIANTS[4]] {
            // The timer starts at tick 1, MSR completes at tick 2 for delay=1.
            for (load, delay, expected) in [(4, 16, 0), (32, 1, 31)] {
                let mut m = machine(
                    backend,
                    variant.plan(),
                    object::pod::bytes_of_slice(&program),
                    &[],
                    CacheMode::Reuse,
                )
                .unwrap();
                m.vm.ram()[0x18..0x24].copy_from_slice(object::pod::bytes_of_slice(&handler));
                // IRQ entry clears L1. The handler must still be recovered
                // inside WHP at the exact deadline (or on unmasking).
                warm(&mut m, 0x18);
                let ctx = context(&mut m.vm);
                assert_eq!(ctx.status(), 0xd3);
                assert_eq!(&ctx.cpu.r[..3], &[0, u32::MAX, DTB]);
                ctx.board.access(0, board::SCTL, 4, Some(1 << 15)).unwrap();
                ctx.cpu.r[1..7].copy_from_slice(&[TIMER, VIC, load, 0xa3, TIMER_LINE, delay]);
                ctx.cpu.r[13] = 0x800000;
                ctx.sys.sp_lr[2] = [0x100000, 0];
                assert_eq!(run_until_event(&mut m), ARM_EVENT);
                let ctx = context(&mut m.vm);
                let b = &ctx.board;
                assert_eq!((b.interrupts, b.acks, b.exceptions, b.mmio), (1, 1, 0, 5));
                assert_eq!((b.interrupted_pc, b.ack_pc), (ENTRY + 24, 0x1c));
                assert_eq!(b.irq_tick, if delay == 1 { 33 } else { 17 });
                assert_eq!(b.ticks, b.irq_tick + 1);
                assert_eq!(ctx.reuse.hits, 1);
                assert_eq!((ctx.cpu.r[0], ctx.cpu.r[8]), (expected, 1));
                assert_eq!(ctx.cpu.r[13], 0x800000);
                assert_eq!(ctx.sys.sp_lr[2], [0x100000, ENTRY + 28]);
                assert_eq!(ctx.status(), ctx.sys.saved[2]);
                assert_eq!(ctx.sys.mode(), SVC);
                assert_eq!(ctx.exec.key, u64::from(ENTRY + 24));
                assert!(m.translations < 8);
            }
        }
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn translated_uart_never_cached_and_checks_permissions_and_width() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let va = 0x400f_1000u32;
    let program: [u32; 6] = [
        0xe5c1_0000, // STRB r0,[r1]
        0x05c1_0000, // skipped
        0xe591_2018, // LDR r2,[r1,#24]
        0xe581_3000, // STR r3,[r1]
        0xe5c4_0000, // wrong width for timer
        0xeaff_fffe,
    ];
    for backend in BACKENDS {
        for variant in [VARIANTS[1], VARIANTS[4]] {
            for user in [false, true] {
                let mut m = machine(
                    backend,
                    variant.plan(),
                    object::pod::bytes_of_slice(&program),
                    &[],
                    CacheMode::Reuse,
                )
                .unwrap();
                let ram = m.vm.ram();
                ram[0x4000..0x4004].copy_from_slice(&0xc12u32.to_le_bytes());
                ram[0x5000..0x5004].copy_from_slice(&0x1010_0412u32.to_le_bytes());
                let ctx = context(&mut m.vm);
                ctx.exec.left = 1;
                ctx.sys.cp.ttbr = 0x4000;
                ctx.sys.cp.c1 |= 1;
                ctx.sys.cp.domains = 1;
                if user {
                    ctx.sys.control = USR;
                }
                ctx.cpu.r[..5].copy_from_slice(&[65, va, 0, 66, 0x400e_2000]);
                assert_eq!(run_until_event(&mut m), BUDGET);
                let ctx = context(&mut m.vm);
                let b = &ctx.board;
                assert_eq!(ctx.sys.mode(), crate::arm_system::ABT);
                assert_eq!(ctx.exec.key, 16);
                if user {
                    assert_eq!(
                        (ctx.sys.cp.dfsr, ctx.sys.cp.far, b.mmio, b.used),
                        (13, va, 0, 0)
                    );
                } else {
                    assert_eq!(
                        (ctx.sys.cp.dfsr, ctx.sys.cp.far, b.mmio, b.used),
                        (8, 0x400e_2000, 3, 2)
                    );
                    assert_eq!(&b.serial[..2], b"AB");
                    assert_eq!(ctx.cpu.r[2], 0x90);
                }
            }
        }
    }
}

#[test]
fn pl011_fifo_backpressure_masking_and_rearming() {
    let mut b = board();
    assert!(!b.input_ready());
    assert!(!b.receive(0));
    b.access(0, UART + 0x30, 2, Some(0x301)).unwrap();
    b.access(0, UART + 0x2c, 2, Some(0x70)).unwrap();
    b.access(0, VIC + 16, 4, Some(UART_LINE)).unwrap();
    let mut console = Console::default();
    let stream = (0..48).collect::<Vec<u8>>();
    console.enqueue(&stream).unwrap();
    for batch in 0..3 {
        assert!(b.input_ready());
        assert_eq!(console.feed(|byte| b.receive(byte)), batch < 2);
        assert!(!b.input_ready());
        assert_eq!(b.access(0, UART + 0x18, 2, None), Some(0xc0));
        assert_eq!(b.access(0, UART + 0x3c, 2, None), Some(16));
        assert_eq!(b.access(0, UART + 0x40, 2, None), Some(0));
        assert_eq!(b.deadline, u64::MAX);
        b.access(0, UART + 0x38, 2, Some(16)).unwrap();
        assert_eq!(b.deadline, 0);
        b.irq(0xabc);
        assert_eq!(b.access(0, VIC, 4, None), Some(UART_LINE));
        b.access(0, UART + 0x44, 2, Some(16)).unwrap();
        assert_eq!(b.access(0, VIC, 4, None), Some(0));
        for i in 0..16 {
            assert_eq!(b.access(0, UART, 1, None), Some(batch * 16 + i));
        }
        assert_eq!(b.access(0, UART + 0x18, 2, None), Some(0x90));
        b.access(0, UART + 0x38, 2, Some(0)).unwrap();
    }
    assert_eq!((b.uart_interrupts, b.rx_bytes, b.interrupts), (3, 48, 0));
}

#[test]
fn simultaneous_uart_timeout_and_timer_wake_and_clear_independently() {
    let mut b = board();
    b.wait();
    assert_eq!(b.ticks, 0);
    b.access(0, board::SCTL, 4, Some(1 << 15)).unwrap();
    b.access(0, TIMER, 4, Some(278)).unwrap();
    b.access(0, TIMER + 8, 4, Some(0xa3)).unwrap();
    for (r, v) in [
        (0x24, 13),
        (0x28, 1),
        (0x2c, 0x70),
        (0x30, 0x301),
        (0x38, 0x50),
    ] {
        b.access(0, UART + r, 2, Some(v)).unwrap();
    }
    assert!(b.receive(b'z'));
    b.access(0, VIC + 16, 4, Some(TIMER_LINE | UART_LINE))
        .unwrap();
    assert_eq!(b.deadline, 278);
    b.wait();
    b.wait();
    assert_eq!((b.ticks, b.idle_ticks, b.deadline), (278, 278, 0));
    // Resume with two simultaneously pending sources and one unread byte.
    let encoded = serde_json::to_vec(&b).unwrap();
    let mut restored: board::Board = serde_json::from_slice(&encoded).unwrap();
    assert!(restored == b);
    let b = &mut restored;
    b.irq(0x8000);
    assert_eq!((b.interrupts, b.uart_interrupts), (1, 1));
    assert_eq!(b.access(0, VIC, 4, None), Some(TIMER_LINE | UART_LINE));
    b.access(0, VIC + 20, 4, Some(TIMER_LINE)).unwrap();
    b.irq(0x8100);
    assert_eq!((b.interrupts, b.uart_interrupts), (1, 2));
    assert_eq!(b.access(0, UART + 0x40, 2, None), Some(64));
    assert_eq!(b.access(0, UART, 2, None), Some(b'z'.into()));
    assert_eq!(b.access(0, VIC + 8, 4, None), Some(TIMER_LINE));
    b.access(0, TIMER + 12, 4, Some(1)).unwrap();
    assert_eq!((b.acks, b.event, b.deadline), (1, 1, u64::MAX));
}

#[test]
fn block_level_survives_vic_masking_and_wakes_alongside_uart_and_timer() {
    use board::BLOCK_LINE;
    let mut b = board();
    b.block_irq(true);
    assert_eq!(b.access(0, VIC + 8, 4, None), Some(BLOCK_LINE));
    assert_eq!(b.access(0, VIC, 4, None), Some(0));
    assert_eq!(b.deadline, u64::MAX);
    b.access(0, board::SCTL, 4, Some(1 << 15)).unwrap();
    b.access(0, TIMER, 4, Some(10)).unwrap();
    b.access(0, TIMER + 8, 4, Some(0xa3)).unwrap();
    b.access(0, VIC + 16, 4, Some(TIMER_LINE | UART_LINE | BLOCK_LINE))
        .unwrap();
    b.wait();
    assert_eq!((b.ticks, b.deadline), (0, 0));
    b.irq(ENTRY);
    b.access(0, VIC + 20, 4, Some(BLOCK_LINE)).unwrap();
    assert_eq!(b.deadline, 10);
    b.wait();
    b.access(0, UART + 0x30, 4, Some(0x301)).unwrap();
    b.access(0, UART + 0x38, 4, Some(16)).unwrap();
    assert!(b.receive(b'x'));
    b.access(0, VIC + 16, 4, Some(BLOCK_LINE)).unwrap();
    b.irq(ENTRY);
    assert_eq!(
        (b.block_interrupts, b.uart_interrupts, b.interrupts),
        (2, 1, 1)
    );
    assert_eq!(
        b.access(0, VIC, 4, None),
        Some(BLOCK_LINE | UART_LINE | TIMER_LINE)
    );
    b.block_irq(false);
    assert_eq!(b.access(0, VIC, 4, None), Some(UART_LINE | TIMER_LINE));
    b.access(0, TIMER + 12, 4, Some(1)).unwrap();
    assert_eq!(b.access(0, UART, 1, None), Some(b'x'.into()));
    assert_eq!(b.deadline, u64::MAX);
}

#[test]
fn versatile_reset_requires_unlock_and_reset_bits() {
    let mut b = board();
    let lock = board::SYS + 0x20;
    let reset = board::SYS + 0x40;
    assert_eq!(b.access(0, lock, 2, Some(0xa05f)), None);
    for key in [0, 0xbad, 0xa05f] {
        b.access(0, lock, 4, Some(key)).unwrap();
        if key == 0xa05f {
            b.access(0, lock, 4, Some(0)).unwrap();
        }
        b.access(0, reset, 4, Some(0x105)).unwrap();
        assert_eq!((b.event, b.reboot), (0, 0));
    }
    b.access(0, lock, 4, Some(0xa05f)).unwrap();
    for value in [5, 0x100, 0x107] {
        b.access(0, reset, 4, Some(value)).unwrap();
        assert_eq!((b.event, b.reboot), (0, 0));
    }
    assert_eq!(b.access(0, reset, 4, None), Some(0));
    b.access(0, reset, 4, Some(0x105)).unwrap();
    assert_eq!((b.event, b.reboot, b.poweroff), (1, 1, 0));
    assert!(Session::default().reboot().is_err());
}

#[test]
fn poweroff_requires_word_write_and_completed_session() {
    let mut b = board();
    let pa = board::SYS + board::POWEROFF;
    assert_eq!(b.access(0, pa, 4, None), Some(0));
    assert_eq!(b.access(0, pa, 1, Some(1)), None);
    assert_eq!(b.access(0, pa, 4, Some(2)), None);
    assert_eq!((b.poweroff, b.event), (0, 0));
    b.access(0, pa, 4, Some(1)).unwrap();
    assert_eq!((b.poweroff, b.event), (1, 1));
    assert!(Session::default().shutdown().is_err());
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn masked_idle_resumes_for_uart_then_guest_powers_off() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let program: [u32; 4] = [
        0xee07_0f90, // wait, IRQ masked
        0xe321_f053, // enable IRQ in SVC
        0xe582_3000, // power off
        0xeaff_fffe,
    ];
    let handler: [u32; 2] = [0xe5d1_0000, 0xe25e_f004]; // LDRB r0,[r1]; SUBS pc,lr,#4
    for backend in BACKENDS {
        for variant in [VARIANTS[1], VARIANTS[4]] {
            let mut m = machine(
                backend,
                variant.plan(),
                object::pod::bytes_of_slice(&program),
                &[],
                CacheMode::Reuse,
            )
            .unwrap();
            m.vm.ram()[0x18..0x20].copy_from_slice(object::pod::bytes_of_slice(&handler));
            let ctx = context(&mut m.vm);
            ctx.cpu.r[1..4].copy_from_slice(&[UART, board::SYS + board::POWEROFF, 1]);
            let b = &mut ctx.board;
            for (r, v) in [
                (0x24, 13),
                (0x28, 1),
                (0x2c, 0x70),
                (0x30, 0x301),
                (0x38, 0x50),
            ] {
                b.access(0, UART + r, 2, Some(v)).unwrap();
            }
            b.access(0, VIC + 16, 4, Some(UART_LINE)).unwrap();
            assert!(b.receive(99));
            assert_eq!(run_until_event(&mut m), ARM_EVENT);
            let ctx = context(&mut m.vm);
            let b = &ctx.board;
            assert_eq!((ctx.cpu.r[0], ctx.sys.mode(), b.poweroff), (99, SVC, 1));
            assert_eq!((b.uart_interrupts, b.interrupts, b.idle_ticks), (1, 0, 277));
            assert_eq!(ctx.sys.sp_lr[2][1], ENTRY + 12);
        }
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn user_transfer_and_swap_cannot_power_off_through_kernel_mapping() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    for backend in BACKENDS {
        for (op, fsr) in [(0xe4a1_0004u32, 13), (0xe101_2090, 8)] {
            let program = [0xe591_3000, op, 0xeaff_fffe]; // LDR, then STRT or SWP
            let mut m = machine(
                backend,
                VARIANTS[4].plan(),
                object::pod::bytes_of_slice(&program),
                &[],
                CacheMode::Reuse,
            )
            .unwrap();
            m.vm.ram()[0x4000..0x4004].copy_from_slice(&0xc12u32.to_le_bytes());
            m.vm.ram()[0x5000..0x5004].copy_from_slice(&(board::SYS | 0x412).to_le_bytes());
            let ctx = context(&mut m.vm);
            ctx.exec.left = 1;
            ctx.sys.cp.ttbr = 0x4000;
            ctx.sys.cp.c1 |= 1;
            ctx.sys.cp.domains = 1;
            let va = 0x40000000 + board::POWEROFF;
            ctx.cpu.r[..4].copy_from_slice(&[1, va, 42, 99]);
            assert_eq!(run_until_event(&mut m), BUDGET);
            let ctx = context(&mut m.vm);
            assert_eq!(ctx.sys.mode(), crate::arm_system::ABT);
            assert_eq!((ctx.sys.cp.dfsr, ctx.sys.cp.far), (fsr, va));
            assert_eq!(ctx.board.data_aborts, 1);
            assert_eq!(&ctx.cpu.r[..4], &[1, va, 42, 0]);
            assert_eq!((ctx.board.poweroff, ctx.board.mmio), (0, 1));
        }
    }
}

// Pretranslate identity-mapped RAM while stopped, without charging ticks.
fn warm(m: &mut Machine<'_>, key: u32) {
    context(&mut m.vm).fetch_pa = key & !1;
    assert!(m.translate(key, BLOCK_WORDS).unwrap());
}

fn put(m: &mut Machine<'_>, address: u32, words: &[u32]) {
    let bytes = object::pod::bytes_of_slice(words);
    m.vm.ram()[address as usize..][..bytes.len()].copy_from_slice(bytes);
}

fn each_plan(mut test: impl FnMut(Backend, Variant, CacheMode)) {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    for backend in BACKENDS {
        for variant in [VARIANTS[1], VARIANTS[4]] {
            for cache in [CacheMode::Reuse, CacheMode::ArmDisk] {
                test(backend, variant, cache);
            }
        }
    }
}

fn cached(backend: Backend, variant: Variant, cache: CacheMode, words: &[u32]) -> Machine<'static> {
    machine(
        backend,
        variant.plan(),
        object::pod::bytes_of_slice(words),
        &[],
        cache,
    )
    .unwrap()
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn virtio_refills_resume_inside_one_block_with_live_registers() {
    each_plan(|backend, variant, cache| {
        let mut m = cached(
            backend,
            variant,
            cache,
            &[
                0xe287_7001, // ADD r7,r7,#1
                0xe581_7014, // STR r7,[r1,#0x14] select high features
                0xe086_6007, // ADD r6,r6,r7
                0xe591_2010, // LDR r2,[r1,#0x10] VERSION_1
                0xe085_5002, // ADD r5,r5,r2
                0xeaff_fffe,
            ],
        );
        let mut disk = devices::scratch();
        let mut output = Output {
            disk: Some(&mut disk),
            ..Output::default()
        };
        let ctx = context(&mut m.vm);
        ctx.exec.left = 1;
        ctx.board.disk = 1;
        ctx.cpu.r[..8].copy_from_slice(&[9, VIRTIO, 8, 7, 6, 5, 4, 0]);
        for (offset, store) in [(0x14, 1), (0x10, 0)] {
            assert_eq!(run_until_event(&mut m), SYNC_MMIO);
            let b = &context(&mut m.vm).board;
            assert_eq!(
                (b.last_pa, b.block_store, b.ticks),
                (VIRTIO + offset, store, 1)
            );
            output.complete_block(&mut m.vm).unwrap();
        }
        assert_eq!(run_until_event(&mut m), BUDGET);
        let ctx = context(&mut m.vm);
        assert_eq!(&ctx.cpu.r[..8], &[9, VIRTIO, 1, 7, 6, 6, 5, 1]);
        assert_eq!(
            (
                ctx.exec.left,
                ctx.board.ticks,
                ctx.board.mmio,
                output.counts.mmio
            ),
            (0, 1, 2, 2)
        );
        assert_eq!(ctx.exec.refills, 0);
    });
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn reboot_and_restore_start_with_empty_roots_and_bind_the_current_mode() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    for policy in [Policy::Retained, Policy::Large] {
        let make = || {
            let mut m = super::machine(
                Backend::Shadow,
                VARIANTS[1].plan(),
                object::pod::bytes_of_slice(&[0xe5910000u32, 0xeafffffd]),
                &[],
                CacheMode::ArmDisk,
                None,
                policy,
            )
            .unwrap();
            put(&mut m, 0x4000, &[0xc12]);
            put(&mut m, 0x5000, &[0x200c12, 0x300c12]);
            put(&mut m, 0x200000, &[42]);
            m
        };
        let mut source = make();
        let c = context(&mut source.vm);
        c.cpu.r[1] = 0x4000_0000;
        c.sys.control = USR;
        c.sys.cp.c1 |= 1;
        c.sys.cp.ttbr = 0x4000;
        c.sys.cp.domains = 1;
        c.exec.left = 2;
        assert_eq!(run_until_event(&mut source), BUDGET);
        assert_eq!(context(&mut source.vm).exec.refills, 1);
        let saved = (source, Output::default()).state();
        let mut fresh = (make(), Output::default());
        let c = context(&mut fresh.0.vm);
        assert_eq!((c.sys.mode(), c.mapping.misses), (SVC, 0));
        fresh.restore(&saved);
        let c = context(&mut fresh.0.vm);
        assert_eq!((c.sys.mode(), c.mapping.misses), (USR, 0));
        c.exec.left = 2;
        fresh.0.vm.resume().unwrap();
        assert_eq!(run_until_event(&mut fresh.0), BUDGET);
        let c = context(&mut fresh.0.vm);
        assert_eq!((c.cpu.r[0], c.mapping.misses, c.exec.refills), (42, 1, 1));
        assert_eq!(c.mapping.large, u64::from(policy == Policy::Large));
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn checkpoint_between_blocks_does_not_reissue_synchronous_mmio() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    for backend in BACKENDS {
        let code = [
            0xe581_7014_u32,
            0xe591_2010,
            0xeaff_ffff,
            0xe282_2001,
            0xeaff_fffe,
        ];
        let make = || {
            machine(
                backend,
                Plan::new(false, &[]),
                object::pod::bytes_of_slice(&code),
                &[],
                CacheMode::ArmDisk,
            )
            .unwrap()
        };
        let mut disk = devices::scratch();
        let mut m = make();
        let mut out = Output {
            disk: Some(&mut disk),
            ..Default::default()
        };
        let c = context(&mut m.vm);
        c.cpu.r[1] = VIRTIO;
        c.cpu.r[7] = 1;
        c.board.disk = 1;
        c.board.session = 1;
        c.exec.left = 1;
        for _ in 0..2 {
            assert_eq!(run_until_event(&mut m), SYNC_MMIO);
            out.complete_block(&mut m.vm).unwrap();
        }
        assert_eq!(run_until_event(&mut m), BUDGET);
        let saved = (m, out).state();
        let mut fresh = (make(), Output::default());
        fresh.restore(&saved);
        assert!(fresh.state() == saved);
        assert_eq!(fresh.1.counts.mmio, 2);
        context(&mut fresh.0.vm).exec.left = 1;
        fresh.0.vm.resume().unwrap();
        assert_eq!(run_until_event(&mut fresh.0), BUDGET);
        let c = context(&mut fresh.0.vm);
        assert_eq!((c.board.ticks, c.cpu.r[2], c.board.mmio), (2, 2, 2));
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn masked_idle_wakes_and_guest_acknowledges_virtio_through_the_vic() {
    each_plan(|backend, variant, cache| {
        let mut m = cached(
            backend,
            variant,
            cache,
            &[
                0xee07_0f90, // wait with IRQ masked
                0xe321_f053, // enable IRQ in SVC
                0xe582_3000, // power off after exception return
                0xeaff_fffe,
            ],
        );
        put(
            &mut m,
            0x18,
            &[
                0xe591_0060, // read interrupt status into r0
                0xe581_0064, // acknowledge r0
                0xe25e_f004, // SUBS pc,lr,#4
            ],
        );
        let mut file = devices::scratch();
        let mut output = Output {
            disk: Some(&mut file),
            ..Output::default()
        };
        // Start with a completed request waiting for acknowledgement.
        output.block.irq = true;
        let ctx = context(&mut m.vm);
        ctx.cpu.r[1..4].copy_from_slice(&[VIRTIO, board::SYS + board::POWEROFF, 1]);
        ctx.board.disk = 1;
        ctx.board.block_irq(true);
        ctx.board
            .access(0, VIC + 16, 4, Some(board::BLOCK_LINE))
            .unwrap();
        for line in [board::BLOCK_LINE, 0] {
            assert_eq!(run_until_event(&mut m), SYNC_MMIO);
            output.complete_block(&mut m.vm).unwrap();
            assert_eq!(context(&mut m.vm).board.access(0, VIC, 4, None), Some(line));
        }
        assert_eq!(run_until_event(&mut m), ARM_EVENT);
        let ctx = context(&mut m.vm);
        assert_eq!(
            (ctx.cpu.r[0], ctx.sys.mode(), ctx.board.poweroff),
            (1, SVC, 1)
        );
        assert_eq!((ctx.board.block_interrupts, ctx.board.idle_ticks), (1, 0));
        assert!(!output.block.irq);
    });
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn virtio_requires_attachment_word_width_and_access_rights_before_host_exit() {
    each_plan(|backend, variant, cache| {
        for (op, disk, fsr) in [
            (0xe591_0000, 0, 8),  // absent device
            (0xe5c1_0000, 1, 8),  // STRB
            (0xe101_2090, 1, 8),  // SWP
            (0xe4a1_0004, 1, 13), // STRT to privileged mapping
        ] {
            let mut m = cached(backend, variant, cache, &[op, 0xeaff_fffe]);
            put(&mut m, 0x4000, &[0xc12]);
            put(&mut m, 0x5000, &[VIRTIO | 0x412]);
            let ctx = context(&mut m.vm);
            ctx.exec.left = 1;
            ctx.board.disk = disk;
            ctx.sys.cp.ttbr = 0x4000;
            ctx.sys.cp.c1 |= 1;
            ctx.sys.cp.domains = 1;
            ctx.cpu.r[1] = 0x4000_0000;
            assert_eq!(run_until_event(&mut m), BUDGET);
            let ctx = context(&mut m.vm);
            assert_eq!(
                (ctx.sys.cp.dfsr, ctx.sys.cp.far, ctx.board.mmio),
                (fsr, 0x4000_0000, 0)
            );
        }
    });
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn l1_collisions_preserve_pins_and_charge_one_tick_per_block() {
    let alias = ENTRY + 0x4000;
    assert_eq!(dispatch_slot(ENTRY.into()), dispatch_slot(alias.into()));
    assert_ne!(CachedBlock::slot(ENTRY), CachedBlock::slot(alias));
    each_plan(|backend, variant, cache| {
        let mut m = cached(backend, variant, cache, &[0xe287_7001, 0xe12f_ff11]); // ADD r7,#1; BX r1
        put(&mut m, alias, &[0xe286_6001, 0xe12f_ff12]); // ADD r6,#1; BX r2
        warm(&mut m, ENTRY);
        warm(&mut m, alias);
        let ctx = context(&mut m.vm);
        ctx.cpu.r[1..3].copy_from_slice(&[alias, ENTRY]);
        ctx.exec.left = 7;
        assert_eq!(m.vm.run().unwrap(), BUDGET);
        let ctx = context(&mut m.vm);
        assert_eq!((ctx.reuse.probes, ctx.reuse.hits), (7, 7));
        assert_eq!(
            (ctx.exec.left, ctx.board.ticks, ctx.exec.key),
            (0, 7, alias.into())
        );
        assert_eq!(&ctx.cpu.r[6..8], &[3, 4]);
    });
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn l2_collisions_and_recycling_never_execute_stale_targets() {
    let aliases: Vec<_> = (1..RAM_BYTES / 4)
        .map(|i| i * 4)
        .filter(|&pc| pc != ENTRY && CachedBlock::slot(pc) == CachedBlock::slot(ENTRY))
        .take(4)
        .collect();
    each_plan(|backend, variant, cache| {
        for exhaust in [None, Some(true), Some(false)] {
            let mut m = cached(backend, variant, cache, &[0xe3a0_702a, 0xeaff_fffe]);
            assert_eq!(m.vm.ram().len(), RAM_BYTES as usize);
            warm(&mut m, ENTRY);
            if let Some(code) = exhaust {
                m.vm.cache.exhaust(code);
            }
            // Overwrite L2 or recycle its storage, then evict ENTRY from L1.
            let ways = cache.layout().unwrap().ways;
            for key in aliases[..ways].iter().copied().chain([ENTRY + 0x4000]) {
                put(&mut m, key, &[0xe3a0_7001, 0xeaff_fffe]);
                warm(&mut m, key);
            }
            assert_eq!(m.vm.cache.flushes, usize::from(exhaust.is_some()));
            assert_eq!(
                m.vm.cache.source_flushes,
                usize::from(exhaust == Some(false))
            );
            assert_eq!(m.vm.cache.replacements, usize::from(exhaust.is_none()));
            m.vm.context().left = 1;
            assert_eq!(run_until_event(&mut m), BUDGET);
            assert_eq!(m.returns, 2);
            let ctx = context(&mut m.vm);
            assert_eq!((ctx.cpu.r[7], ctx.reuse.hits, ctx.board.ticks), (42, 0, 1));
        }
    });
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn disk_cache_probes_all_ways_and_updates_without_reordering_fifo() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let keys: Vec<_> = (1..RAM_BYTES / 4)
        .map(|i| i * 4)
        .filter(|&pc| pc % 1024 <= 1016 && CachedBlock::slot(pc) == CachedBlock::slot(ENTRY))
        .take(5)
        .collect();
    assert_eq!(keys.len(), 5);
    for backend in BACKENDS {
        let mut m = cached(backend, VARIANTS[1], CacheMode::ArmDisk, &[]);
        let install = |m: &mut Machine<'_>, pc, value| {
            put(m, pc, &[0xe3a0_7000 | value, 0xeaff_fffe]); // MOV r7,#value
            warm(m, pc);
        };
        let probe = |m: &mut Machine<'_>, pc: u32| {
            // Force an L1 collision in a different L2 set.
            install(m, pc + 0x4000, 99);
            m.vm.prepare(pc.into(), 1).unwrap();
            m.vm.run().unwrap()
        };
        for (i, &key) in keys[..4].iter().enumerate() {
            install(&mut m, key, i as u32);
        }
        install(&mut m, keys[0], 42);
        assert_eq!(probe(&mut m, keys[0]), BUDGET);
        assert_eq!(context(&mut m.vm).cpu.r[7], 42);
        assert_eq!(m.vm.cache.replacements, 0);
        install(&mut m, keys[4], 4);
        for (i, &key) in keys.iter().enumerate().skip(1) {
            assert_eq!(probe(&mut m, key), BUDGET);
            assert_eq!(context(&mut m.vm).cpu.r[7], i as u32);
        }
        assert_eq!(m.vm.cache.replacements, 1);
        assert_eq!(probe(&mut m, keys[0]), TRANSLATE);
        drop(m);

        // Identical code in a fresh partition must miss both levels.
        let mut cold = cached(backend, VARIANTS[1], CacheMode::ArmDisk, &[]);
        put(&mut cold, keys[4], &[0xe3a0_7004, 0xeaff_fffe]);
        cold.vm.prepare(keys[4].into(), 1).unwrap();
        assert_eq!(cold.vm.run().unwrap(), TRANSLATE);
        assert_eq!(context(&mut cold.vm).reuse.hits, 0);
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn ttbr_switch_rechecks_fetch_and_the_exact_block() {
    each_plan(|backend, variant, cache| {
        // Change TTBR to 0xc000. The same virtual PC now uses a different
        // section. Only a change to the final BX should force translation.
        for (section, tail, expected) in [
            (0x10_0c12, 0xe12f_ff12, 0x5000),
            (0x10_0c12, 0xe12f_ff11, 0x6000),
            (0x10_0c32, 0xe12f_ff12, 12),         // domain 1 denied
            (RAM_BYTES | 0xc12, 0xe12f_ff12, 12), // outside RAM, including L2
        ] {
            let mut m = cached(
                backend,
                variant,
                cache,
                &[0xee02_3f10, 0xe3a0_702a, 0xe12f_ff12, 1],
            );
            put(&mut m, 0x4000, &[0xc12]);
            put(&mut m, 0xc000, &[section]);
            put(&mut m, 0x10_0000 + ENTRY + 4, &[0xe3a0_702a, tail, 2]);
            warm(&mut m, ENTRY + 4);
            let ctx = context(&mut m.vm);
            ctx.exec.left = 2;
            ctx.sys.cp.c1 |= 1;
            ctx.sys.cp.ttbr = 0x4000;
            ctx.sys.cp.domains = 1;
            ctx.cpu.r[1..4].copy_from_slice(&[0x6000, 0x5000, 0xc000]);
            assert_eq!(run_until_event(&mut m), BUDGET);
            let ctx = context(&mut m.vm);
            assert_eq!((ctx.exec.key, ctx.exec.left), (expected, 0));
            assert_eq!(ctx.reuse.hits, u64::from(expected == 0x5000));
            assert_eq!(ctx.reuse.changed, u64::from(expected == 0x6000));
            assert_eq!(ctx.reuse.denied, u64::from(expected == 12));
            assert_eq!(ctx.board.prefetch_aborts, u64::from(expected == 12));
            assert_eq!(ctx.board.data_aborts, 0);
            if expected == 12 {
                assert_eq!(
                    (ctx.board.ticks, ctx.cpu.r[7], ctx.cpu.r[14]),
                    (1, 0, ENTRY + 8)
                );
                assert_eq!(ctx.sys.cp.ifsr, if section & 32 != 0 { 0x19 } else { 8 });
            } else {
                assert_eq!((ctx.board.ticks, ctx.cpu.r[7]), (2, 42));
            }
            assert_eq!(m.returns, 2 + usize::from(expected == 0x6000));
        }
    });
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn exception_return_cannot_restore_privileged_code_for_user() {
    each_plan(|backend, variant, cache| {
        let mut m = cached(
            backend,
            variant,
            cache,
            &[0xe1b0_f00e, 0xe3a0_702a, 0xeaff_fffe],
        );
        put(&mut m, 0x4000, &[0x412]); // privileged section
        warm(&mut m, ENTRY + 4);
        let ctx = context(&mut m.vm);
        ctx.exec.left = 2;
        ctx.sys.cp.c1 |= 1;
        ctx.sys.cp.ttbr = 0x4000;
        ctx.sys.cp.domains = 1;
        ctx.cpu.r[14] = ENTRY + 4;
        ctx.sys.saved[3] = USR;
        assert_eq!(run_until_event(&mut m), BUDGET);
        let ctx = context(&mut m.vm);
        assert_eq!(
            (ctx.exec.key, ctx.sys.cp.ifsr, ctx.sys.saved[4]),
            (12, 13, USR)
        );
        assert_eq!(
            (
                ctx.cpu.r[7],
                ctx.reuse.denied,
                ctx.reuse.hits,
                ctx.board.ticks
            ),
            (0, 1, 0, 1)
        );
    });
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn instruction_invalidation_rechecks_last_word_only_inside_block() {
    each_plan(|backend, variant, cache| {
        for patch in [true, false] {
            // Store through a writable address and invalidate I-cache by MVA.
            let mut words = [0xe1a0_0000u32; BLOCK_WORDS + 3];
            words[0] = 0xe581_2000;
            words[1] = 0xee07_1f35;
            words[BLOCK_WORDS + 1] = 0xe3a0_7001;
            let mut m = cached(backend, variant, cache, &words);
            warm(&mut m, ENTRY + 8);
            let ctx = context(&mut m.vm);
            ctx.exec.left = 2;
            ctx.cpu.r[1] = ENTRY + 8 + 4 * (BLOCK_WORDS as u32 - u32::from(patch));
            ctx.cpu.r[2] = 0xe3a0_7002;
            assert_eq!(run_until_event(&mut m), BUDGET);
            let ctx = context(&mut m.vm);
            assert_eq!((ctx.board.ticks, ctx.cpu.r[7]), (2, 1 + u32::from(patch)));
            assert_eq!(
                (ctx.reuse.hits, ctx.reuse.changed),
                (u64::from(!patch), u64::from(patch))
            );
        }
    });
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn arm_thumb_aliases_have_independent_l2_entries() {
    each_plan(|backend, variant, cache| {
        // ARM MOV r2,#42; BX r1. In Thumb, MOVS r0,#42; B +0x742.
        let mut m = cached(backend, variant, cache, &[0xe3a0_202a, 0xe12f_ff11]);
        warm(&mut m, ENTRY);
        warm(&mut m, ENTRY | 1);
        let ctx = context(&mut m.vm);
        ctx.exec.left = 2;
        ctx.cpu.r[1] = ENTRY | 1;
        assert_eq!(m.vm.run().unwrap(), BUDGET);
        let ctx = context(&mut m.vm);
        assert_eq!(
            (ctx.reuse.hits, ctx.exec.key, ctx.board.ticks),
            (2, u64::from(ENTRY + 0x747), 2)
        );
        assert_eq!((ctx.cpu.r[0], ctx.cpu.r[2]), (42, 42));
    });
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn thumb_lookahead_is_compared_but_the_next_halfword_is_ignored() {
    each_plan(|backend, variant, cache| {
        for patch in [true, false] {
            // Start at the upper halfword. BL consumes a 65th halfword.
            let mut words = [0x2001_2001; BLOCK_WORDS / 2 + 2];
            words[BLOCK_WORDS / 2] = 0xf800_f000;
            let mut m = cached(backend, variant, cache, &words);
            warm(&mut m, ENTRY + 3);
            put(&mut m, ENTRY + 0x4000, &[0xeaff_fffe]);
            warm(&mut m, ENTRY + 0x4000);
            let tail = ENTRY as usize + BLOCK_WORDS * 2 + if patch { 2 } else { 4 };
            m.vm.ram()[tail] ^= 1;
            m.vm.prepare((ENTRY + 3).into(), 1).unwrap();
            assert_eq!(run_until_event(&mut m), BUDGET);
            let ctx = context(&mut m.vm);
            assert_eq!(
                (ctx.reuse.hits, ctx.reuse.changed),
                (u64::from(!patch), u64::from(patch))
            );
            let link = ENTRY + BLOCK_WORDS as u32 * 2 + 5;
            assert_eq!(ctx.cpu.r[14], link);
            assert_eq!(ctx.exec.key, u64::from(link + 2 * u32::from(patch)));
        }
    });
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn split_thumb_calls_and_deferred_faults_stay_out_of_l2() {
    each_plan(|backend, variant, cache| {
        let mut m = cached(backend, variant, cache, &[]);
        let key = 0x4000_03ffu32;
        put(&mut m, 0x5000, &[0x8033]); // domain 1, fine table
        put(&mut m, 0x8000, &[0x10033, 0x12033]); // discontiguous 1 KiB mappings
        put(&mut m, 0x103fc, &[0xf000_0000]);
        put(&mut m, 0x12000, &[0xf801]);
        for denied in [false, true, false] {
            put(&mut m, 0x8004, &[if denied { 0x12013 } else { 0x12033 }]);
            // Force the next access through the L1 miss path.
            put(&mut m, 0x3fc, &[0xeaff_fffe]);
            warm(&mut m, 0x3fc);
            let ctx = context(&mut m.vm);
            ctx.sys = System::initial();
            ctx.sys.cp.c1 |= 1;
            ctx.sys.cp.ttbr = 0x4000;
            ctx.sys.cp.domains = 5;
            ctx.sys.cp.far = 111;
            ctx.sys.control = USR;
            ctx.cpu.r[14] = 0x123;
            m.vm.prepare(key.into(), 1).unwrap();
            assert_eq!(m.vm.run().unwrap(), TRANSLATE);
            m.translate(key, BLOCK_WORDS).unwrap();
            assert_eq!(m.vm.run().unwrap(), BUDGET);
            let ctx = context(&mut m.vm);
            assert_eq!(
                (ctx.reuse.hits, ctx.reuse.changed, ctx.reuse.denied),
                (0, 0, 0)
            );
            if denied {
                assert_eq!(
                    (ctx.exec.key, ctx.sys.cp.ifsr, ctx.sys.cp.far),
                    (12, 31, 111)
                );
                assert_eq!((ctx.sys.sp_lr[0][1], ctx.cpu.r[14]), (0x123, key + 3));
            } else {
                assert_eq!((ctx.exec.key, ctx.cpu.r[14]), (u64::from(key + 6), key + 4));
            }
        }
    });
}
