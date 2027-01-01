use super::*;
use crate::{
    devices::Console,
    guest::Effect,
    rv64::{
        board::{self, Boot, DTB, START},
        supervisor::{execute, interrupt},
    },
    sbi::{BASE, DBCN, Event, SRST, TIME},
};
use sv39::{Config, MODE};

pub(in crate::rv64) const ELF_SBI: &[u8] = include_bytes!("../../../tests/fixtures/rv64-sbi.elf");
pub(in crate::rv64) const OUTPUT: &[u8] = b"Sv39 active\nTimer handled\n";
const BASE_PA: u64 = 0x8000_0000;

#[test]
fn boot_handoff_and_tree() {
    let boot = Boot::supervisor(ELF_SBI).unwrap();
    assert_eq!((boot.entry, boot.rvc), (0x8020_0000, true));
    assert_eq!(boot.sys.config, Config::SBI);
    assert_eq!(
        (
            boot.sys.satp,
            boot.sys.sie,
            boot.sys.sstatus,
            boot.sys.time,
            boot.sys.deadline
        ),
        (0, 0, 0, 0, u64::MAX)
    );
    let mut x = [0; 32];
    x[11] = 0x87e0_0000;
    assert_eq!(boot.x, x);
    let tree = &boot.dtb;
    assert_eq!(&tree[..4], &0xd00d_feedu32.to_be_bytes());
    assert_eq!(
        u32::from_be_bytes(tree[4..8].try_into().unwrap()) as usize,
        tree.len()
    );
    let has = |b: &[u8]| tree.windows(b.len()).any(|w| w == b);
    for b in [
        b"misa,rv64\0".as_slice(),
        b"riscv,sv39\0",
        b"riscv,cpu-intc\0",
        b"rv64imafdc_zicsr_zifencei\0",
        b"memory@80000000\0",
        b"firmware@80000000\0",
        b"no-map\0",
        &10_000_000u32.to_be_bytes(),
    ] {
        assert!(has(b), "{b:?}");
    }
    for n in [128u64 << 20, 2 << 20] {
        assert!(has(&[BASE_PA.to_be_bytes(), n.to_be_bytes()].concat()));
    }
    for b in [
        b"bootargs\0".as_slice(),
        b"virtio,mmio\0",
        b"sifive,plic-1.0.0\0",
        b"ns16550a\0",
    ] {
        assert!(!has(b));
    }
    // Keep the tree consistent with the existing ELF instruction alignment policy.
    let mut plain = ELF_SBI.to_vec();
    plain[48] &= !1; // e_flags, EF_RISCV_RVC
    let boot = Boot::supervisor(&plain).unwrap();
    assert!(!boot.rvc);
    for expected in [
        b"rv64imafd_zicsr_zifencei\0".as_slice(),
        b"d\0zicsr\0zifencei\0",
    ] {
        assert!(boot.dtb.windows(expected.len()).any(|w| w == expected));
    }
}

#[test]
fn physical_image_and_bss_must_fit_between_reservations() {
    let change = |pa: u64, size: u64| {
        let mut elf = ELF_SBI.to_vec();
        for (at, value) in [(16, pa), (24, pa), (40, size)] {
            elf[DATA + at..DATA + at + 8].copy_from_slice(&value.to_le_bytes());
        }
        elf
    };
    assert!(Boot::supervisor(&change(DTB - 4096, 4096)).is_ok());
    for bad in [
        change(DTB - 4096, 4097),
        change(DTB, 4096),
        change(START - 4096, 4096),
        change(START, 4096),
        change(0, 4096),
        change(START + (1 << 32), 4096),
        change(START + 4096, u64::MAX),
    ] {
        assert!(Boot::supervisor(&bad).is_err());
    }
    for bad in [
        super::supervisor::ELF_S,
        &ELF_SBI[..64],
        include_bytes!("../../../tests/fixtures/rv32-sbi.elf").as_slice(),
    ] {
        assert!(Boot::supervisor(bad).is_err());
    }
    assert!(Image::load_supervisor(ELF_SBI).is_err());
}

#[test]
fn checked_physical_addresses_at_every_walk_level() {
    let mut ram = [0; 4 * 512];
    let mut sys = Boot::supervisor(ELF_SBI).unwrap().sys;
    for (access, cause) in [(Fetch, 1), (Load, 5), (Store, 7)] {
        for bad in [BASE_PA - 1, BASE_PA + 16384, BASE_PA + (1 << 32), u64::MAX] {
            assert_eq!(sv39::walk(&mut ram, &sys, bad, access), Err(cause));
        }
        assert_eq!(
            sv39::walk(&mut ram, &sys, BASE_PA + 16383, access)
                .unwrap()
                .pa,
            16383
        );
    }
    let satp = MODE | (BASE_PA >> 12);
    let pte = |i: u64| ((BASE_PA >> 12) + i) << 10;
    ram[0] = pte(1) | V;
    ram[512] = pte(2) | V;
    ram[1024] = pte(3) | V | R | W | X;
    sys.satp = satp;
    assert_eq!(sv39::walk(&mut ram, &sys, 4095, Store).unwrap().pa, 16383);
    assert_eq!(ram[1024] & 0xc0, 0xc0);
    for i in [0, 512, 1024] {
        let old = ram[i];
        for address in [0, pte(4), pte(1 << 20)] {
            ram[i] = address | (old & 15);
            assert_eq!(sv39::walk(&mut ram, &sys, 0, Fetch), Err(1));
            assert_eq!(ram[i], address | (old & 15));
        }
        ram[i] = old;
    }
    sys.satp = satp | (1 << 20);
    assert_eq!(sv39::walk(&mut ram, &sys, 0, Load), Err(5));
}

#[test]
fn rv64_sbi_preserves_width_and_checks_whole_buffers() {
    let mut console = Console::default();
    let mut ram = [0x5a; 8192];
    let mut invoke = |eid: u64, fid: u64, a0: u64, a1: u64, a2: u64| {
        let mut args = [a0, a1, a2, 33, 44, 55, fid, eid];
        let event = board::call(&mut args, &mut ram, &mut console);
        assert_eq!(args[2..], [a2, 33, 44, 55, fid, eid]);
        (args[0] as i64, args[1], event, console.output.len())
    };
    assert_eq!(invoke(BASE.into(), 0, 0, 0, 0), (0, 2 << 24, None, 0));
    let v = invoke(BASE.into(), 2, 0, 0, 0).1;
    assert_eq!(
        format!("{}.{}.{}", v >> 16, (v >> 8) & 255, v & 255),
        env!("CARGO_PKG_VERSION")
    );
    for eid in [BASE, TIME, DBCN, SRST] {
        assert_eq!(invoke(BASE.into(), 3, eid.into(), 0, 0).1, 1);
        assert_eq!(invoke(eid.into(), 1 << 32, 0, 0, 0).0, -2);
        assert_eq!(invoke((1 << 32) + u64::from(eid), 0, 0, 0, 0).0, -2);
    }
    assert_eq!(invoke(RESULT_CALL.into(), 0, 0, 0, 0).0, -2);
    let time = 0x1_0000_1234;
    assert_eq!(
        invoke(TIME.into(), 0, time, 0x5678, 0),
        (0, 0, Some(Event::TimerSet(time)), 0)
    );
    let d = u64::from(DBCN);
    for fid in [0, 1] {
        for (n, pa, hi) in [
            (1, BASE_PA - 1, 0),
            (1, BASE_PA + 8192, 0),
            (2, BASE_PA + 8191, 0),
            (1, BASE_PA + (1 << 32), 0),
            (1, BASE_PA, 1),
            (8193, BASE_PA, 0),
            (u64::MAX, BASE_PA, 0),
        ] {
            assert_eq!(invoke(d, fid, n, pa, hi), (-3, 0, None, 0));
        }
    }
    assert_eq!(
        invoke(d, 0, 8192, BASE_PA, 0),
        (0, 4096, Some(Event::Console), 4096)
    );
    assert_eq!(invoke(d, 1, 2, BASE_PA, 0), (0, 0, None, 0));
    assert_eq!(invoke(d, 2, 0x5a, 0, 0), (0, 0, Some(Event::Console), 1));
    for (kind, reset) in [(0, Event::Shutdown), (1, Event::Reboot), (2, Event::Reboot)] {
        assert_eq!(invoke(SRST.into(), 0, kind, 0, 0).2, Some(reset));
        assert_eq!(
            invoke(SRST.into(), 0, kind, 1, 0).2,
            Some(Event::SystemFailure)
        );
    }
    assert_eq!(invoke(SRST.into(), 0, 3, 0, 0).0, -3);
}

#[test]
fn timer_csrs_wake_and_delivery_are_independent() {
    let mut c = sv39::Context {
        sys: Boot::supervisor(ELF_SBI).unwrap().sys,
        ..Default::default()
    };
    c.sys.vector_set = 1;
    c.sys.stvec = START;
    c.exec.key = HIGH_HALF;
    let wfi = 0x1050_0073;
    let read = 0xc010_22f3;
    c.sys.deadline = (1 << 32) + 7;
    execute(&mut c, wfi).unwrap(); // STIE masked
    assert_eq!(c.sys.time, 0);
    c.sys.sie = 32;
    execute(&mut c, wfi).unwrap(); // SIE masked
    assert_eq!(
        (c.sys.time, c.sys.idle_ticks, c.sys.sip()),
        (c.sys.deadline, c.sys.deadline, 32)
    );
    execute(&mut c, 0x1440_1073).unwrap();
    assert_eq!(c.sys.sip(), 32);
    assert_eq!(interrupt(&mut c), Effect::None);
    for bad in [0xc010_1073, 0xc810_22f3] {
        assert_eq!(execute(&mut c, bad), Err((2, bad.into())));
    }
    c.sys.user = 1;
    for bad in [read, wfi, 0x1040_22f3] {
        assert_eq!(execute(&mut c, bad), Err((2, bad.into())));
    }
    c.sys.scounteren = 2;
    execute(&mut c, read).unwrap();
    assert_eq!(c.x[5], c.sys.deadline);
    assert_eq!(execute(&mut c, 0x73), Err((8, 0)));
    c.reservation = 3;
    let pc = c.exec.key;
    assert_eq!(interrupt(&mut c), Effect::All);
    assert_eq!(
        (c.sys.scause, c.sys.stval, c.sys.sepc, c.reservation),
        (1 << 63 | 5, 0, pc, 0)
    );
    assert_eq!(c.sys.timer_interrupts, 1);
    assert_eq!(interrupt(&mut c), Effect::None);
    c.sys.deadline = u64::MAX;
    execute(&mut c, 0x1020_0073).unwrap();
    assert_eq!((c.sys.user, c.exec.key, c.sys.sip()), (1, pc, 0));
}

// Independent service oracle for the calls made by the standalone fixture.
pub(in crate::rv64) fn service(r: &mut Reference, serial: &mut Vec<u8>) -> Option<Event> {
    let [a0, a1, a2, _, _, _, fid, eid] = r.x[10..18].try_into().unwrap();
    let mut value = 0;
    let event = match (eid, fid) {
        (0x10, 3) => {
            value = u64::from(matches!(a0, 0x10 | 0x54494d45 | 0x4442434e | 0x53525354));
            None
        }
        (0x4442434e, 0) => {
            assert_eq!(a2, 0);
            let at = (a1 - BASE_PA) as usize;
            serial.extend_from_slice(&object::pod::bytes_of_slice(&r.ram)[at..at + a0 as usize]);
            value = a0;
            Some(Event::Console)
        }
        (0x54494d45, 0) => {
            r.sys.deadline = a0;
            Some(Event::TimerSet(a0))
        }
        (0x53525354, 0) if a0 == 0 && a1 == 0 => return Some(Event::Shutdown),
        _ => panic!("unexpected SBI call {eid:#x}/{fid} at {:#x}", r.pc),
    };
    r.x[10] = 0;
    r.x[11] = value;
    event
}

#[test]
fn reference_boot() {
    let mut r = Reference::sbi(&Boot::supervisor(ELF_SBI).unwrap());
    let mut serial = Vec::new();
    for _ in 0..512 {
        if let Err(stop) = r.step() {
            assert_eq!(stop, Stop::Sbi);
            if service(&mut r, &mut serial) == Some(Event::Shutdown) {
                assert_eq!(serial, OUTPUT);
                assert!(r.pc >= HIGH_HALF);
                assert!(r.sys.idle_ticks > 0);
                assert_eq!((r.sys.timer_interrupts, r.sys.deadline), (1, u64::MAX));
                return;
            }
        }
    }
    panic!("SBI fixture did not shut down");
}
