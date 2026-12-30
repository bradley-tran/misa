use super::*;
use std::io::{Read, Seek, SeekFrom};

fn fixture() -> (Config, Vec<u8>, Full) {
    let cfg = Config {
        arm: false,
        backend: Backend::Tlb64,
        mib: 64,
    };
    let mut kernel = vec![0; 64];
    kernel[8..12].copy_from_slice(&super::super::ENTRY.to_le_bytes());
    kernel[16..20].copy_from_slice(&4096u32.to_le_bytes());
    kernel[32] = 2;
    kernel[56..60].copy_from_slice(b"RSC\x05");
    let mut cpu = super::super::load(&kernel, 64, true).unwrap().cpu;
    cpu.reservation = PAGE as u32 + 1;
    cpu.time = 123;
    cpu.deadline = 124;
    let machine = MachineState::Rv32 {
        cpu,
        devices: Devices::default(),
        seen: [true; 4],
        tail: b"partial".to_vec(),
        stopped: true,
        enabled: true,
    };
    let mut console = Console::default();
    console.enqueue(b"echo later\r").unwrap();
    let mut session = Session::checkpoint(false, false);
    session.stage = Stage::Interactive;
    let state = State::new(machine, &session, &console);
    let mut disk = vec![0; DISK_BYTES as usize];
    disk[1028..1032].copy_from_slice(&8192u32.to_le_bytes());
    disk[1048..1052].copy_from_slice(&2u32.to_le_bytes());
    disk[1080..1082].copy_from_slice(&[0x53, 0xef]);
    let mut ram = vec![0; 64 << 20];
    ram[PAGE] = 42;
    (cfg, kernel, Full { state, ram, disk })
}

#[test]
fn file_checks_lengths_version_crc_and_publication() {
    let (cfg, kernel, mut saved) = fixture();
    let dir = std::env::temp_dir().join(format!("misa-checkpoint-test-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("test.misa");
    let last = saved.ram.pop().unwrap();
    assert!(file::write(&path, cfg, &kernel, &saved).is_err());
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    saved.ram.push(last);
    file::write(&path, cfg, &kernel, &saved).unwrap();
    assert!(file::write(&path, cfg, &kernel, &saved).is_err());
    let (read, bytes, full) = file::read(&path).unwrap();
    assert_eq!(read, cfg);
    assert_eq!(bytes, kernel);
    assert!(saved.state == full.state && saved.ram == full.ram && saved.disk == full.disk);
    drop(full);
    let mut f = File::options().read(true).write(true).open(&path).unwrap();
    let len = f.metadata().unwrap().len();
    f.seek(SeekFrom::End(-5)).unwrap();
    f.write_all(&[99]).unwrap();
    drop(f);
    assert!(file::read(&path).err().unwrap().contains("CRC32"));
    let mut f = File::options().read(true).write(true).open(&path).unwrap();
    f.seek(SeekFrom::Start(26)).unwrap();
    f.write_all(b"9.9.9").unwrap();
    drop(f);
    assert!(file::read(&path).err().unwrap().contains("requires Misa"));
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(len - 1)
        .unwrap();
    assert!(file::read(&path).err().unwrap().contains("lengths"));
    fs::write(&path, b"MISA").unwrap();
    assert!(file::read(&path).is_err());
    fs::remove_file(path).unwrap();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn reject_inconsistent_cpu_board_and_queue_lengths() {
    let (cfg, kernel, mut saved) = fixture();
    for bad in [
        Config { mib: 128, ..cfg },
        Config { arm: true, ..cfg },
        Config {
            backend: Backend::ShadowFull,
            ..cfg
        },
    ] {
        assert!(saved.state.validate(bad, &kernel).is_err());
    }
    let MachineState::Rv32 { cpu, .. } = &mut saved.state.machine else {
        unreachable!()
    };
    cpu.host_event = MMIO.into();
    assert!(saved.state.validate(cfg, &kernel).is_err());
    let MachineState::Rv32 { cpu, .. } = &mut saved.state.machine else {
        unreachable!()
    };
    cpu.host_event = 0;
    saved.state.console.input.resize(4097, 0);
    assert!(saved.state.validate(cfg, &kernel).is_err());
}

#[test]
#[ignore = "requires WHP"]
fn separate_restores_keep_mount_and_reservation_but_isolate_changes() {
    let _guard = crate::machine::WHP
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (cfg, kernel, full) = fixture();
    for _ in 0..2 {
        let mut file = disk::private().unwrap();
        let mut g = full.restore(cfg, &kernel, &mut file).unwrap();
        assert!(g.state() == full.state);
        let (vm, disk) = g.parts();
        assert_eq!(vm.memory()[RAM + PAGE], 42);
        assert!(vm.memory()[DISPATCH_TABLE..TLB].iter().all(|&b| b == 0));
        assert!(vm.memory()[TLB..TRACKER + PAGE].iter().all(|&b| b == 0));
        assert!(vm.memory()[SHADOW..RAM].iter().all(|&b| b == 0));
        vm.memory()[RAM + PAGE] = 0;
        assert!(disk::finish(disk).is_err());
        disk.rewind().unwrap();
        let mut value = [0; 4];
        disk.read_exact(&mut value).unwrap();
        assert_eq!(value, [0; 4]);
        disk.rewind().unwrap();
        disk.write_all(b"test").unwrap();
    }
}
