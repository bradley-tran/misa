use super::*;
use crate::{
    arm_system::{SVC, USR},
    machine::WHP,
};
use board::{TIMER, TIMER_LINE, UART, VIC};

#[test]
fn serial_markers_survive_buffer_boundaries() {
    let mut output = Output::default();
    for byte in b"Booting\r\nLinux version 6.12.123 (misa@builder)\r\n" {
        output.observe(&[*byte]).unwrap();
    }
    assert!(output.banner);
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
    let tree = device_tree().unwrap();
    assert_eq!(&tree[..4], &0xd00d_feedu32.to_be_bytes());
    for field in [
        b"arm,versatile-pb\0".as_slice(),
        b"arm,versatile-vic\0",
        b"arm,sp804\0",
        b"arm,pl011\0",
        b"earlycon=pl011,0x101f1000 console=ttyAMA0,115200 loglevel=8\0",
        &1_000_000u32.to_be_bytes(),
        &RAM_BYTES.to_be_bytes(),
    ] {
        assert!(tree.windows(field.len()).any(|v| v == field));
    }
    for address in [VIC, TIMER, UART, board::SCTL] {
        let reg = [address.to_be_bytes(), 4096u32.to_be_bytes()].concat();
        assert!(tree.windows(reg.len()).any(|v| v == reg));
    }
}

#[test]
fn masked_periodic_timer_rearms_and_requires_delivery_before_ack() {
    // SAFETY: mirrors the zeroed partition state. Board contains only integers.
    let mut b = unsafe { std::mem::zeroed::<board::Board>() };
    b.start();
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
                )
                .unwrap();
                m.vm.ram()[0x18..0x24].copy_from_slice(object::pod::bytes_of_slice(&handler));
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
