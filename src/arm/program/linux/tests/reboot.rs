use super::*;

const DISK: CacheMode = CacheMode::ArmDisk;

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn both_arenas_reject_vp_writes_and_only_code_executes() {
    use crate::whp::{Vm, vectors};

    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let layout = CacheLayout::ARM_DISK;
    let offsets = [0, layout.index(), layout.code_offset()];
    // Each region starts with a harmless OUT in case it is executable.
    let fill = |vm: &mut Vm| {
        let (_, local) = vm.storage();
        for offset in offsets {
            local[offset..offset + 2].copy_from_slice(&[0xe6, BREAK]);
        }
        local.as_ptr()
    };
    let mut first = Vm::new(RAM_SIZE, DISK).unwrap();
    let original = fill(&mut first);
    let mut vm = Vm::with_frozen(RAM_SIZE, DISK, Some(first.freeze().unwrap())).unwrap();
    assert_eq!(vm.frozen().unwrap().bytes().as_ptr(), original);
    assert_ne!(fill(&mut vm), original);
    vm.install_x64(vectors().arm_fault);
    let stub = (HIGH + CODE_CACHE) as u64;
    vm.start(stub, 0, 0, 0).unwrap();
    for base in [RAM + RAM_SIZE, RAM + RAM_SIZE + layout.size()] {
        for offset in offsets {
            let gpa = base + offset;
            let address = (HIGH + gpa) as u64;
            let denied = format!("GPA {gpa:#x},");
            vm.redispatch(address).unwrap();
            if offset == layout.code_offset() {
                assert_eq!(vm.run().unwrap(), BREAK);
            } else {
                assert!(vm.run().unwrap_err().contains(&denied));
            }
            // mov rax,address; mov byte ptr [rax],0; out BREAK,al
            let code = &mut vm.memory()[CODE_CACHE..CODE_CACHE + 15];
            code[..2].copy_from_slice(&[0x48, 0xb8]);
            code[2..10].copy_from_slice(&address.to_le_bytes());
            code[10..].copy_from_slice(&[0xc6, 0, 0, 0xe6, BREAK]);
            vm.redispatch(stub).unwrap();
            assert!(vm.run().unwrap_err().contains(&denied));
        }
    }
}

fn restart(first: Machine<'_>, words: &[u32]) -> Machine<'static> {
    let retained = first.vm.freeze().unwrap();
    super::super::machine(
        first.backend,
        VARIANTS[1].plan(),
        object::pod::bytes_of_slice(words),
        &[],
        DISK,
        Some(retained),
        shadow::DEFAULT,
    )
    .unwrap()
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn reboot_keeps_only_l2_and_rechecks_the_first_fetch() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    for backend in BACKENDS {
        let words = [0xe591_0000, 0xeaff_fffe]; // LDR r0,[r1]; B .
        let mut first = cached(backend, VARIANTS[1], DISK, &words);
        put(&mut first, 0x4000, &[123]);
        let c = context(&mut first.vm);
        c.cpu.r[1] = 0x4000;
        c.exec.left = 1;
        assert_eq!(run_until_event(&mut first), BUDGET);
        let c = context(&mut first.vm);
        assert_eq!((c.cpu.r[0], c.exec.refills, c.board.ticks), (123, 1, 1));
        c.board.block_irq(true);
        c.sys.cp.ttbr = 0x4000;
        c.sys.saved[2] = 44;

        let mut m = restart(first, &words);
        assert_eq!(&m.vm.ram()[0x4000..0x4004], &[0; 4]);
        let c = context(&mut m.vm);
        assert!(c.board == board());
        assert_eq!(c.sys, System::initial());
        assert_eq!(c.cpu.r[0], 0);
        assert_eq!(c.retained, ReuseCounts::default());
        c.cpu.r[1] = 0x4000;
        c.exec.left = 1;
        assert_eq!(m.vm.run().unwrap(), BUDGET);
        let c = context(&mut m.vm);
        assert_eq!((c.cpu.r[0], c.exec.refills, c.board.ticks), (0, 1, 1));
        assert_eq!((c.reuse.probes, c.reuse.hits, c.retained.hits), (1, 0, 1));
        assert_eq!(m.translations, 0);
        assert_eq!(m.vm.cache.occupancy(), crate::whp::Occupancy::default());
        assert!(m.vm.freeze().is_err());
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn incompatible_reboot_contract_fails_before_guest_entry() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    for (backend, plan, bytes, cache, services) in [
        (Backend::Tlb256, 1, RAM_BYTES, DISK, DISK),
        (Backend::Shadow, 4, RAM_BYTES, DISK, DISK),
        (Backend::Shadow, 1, RAM_BYTES / 2, DISK, DISK),
        (Backend::Shadow, 1, RAM_BYTES, CacheMode::Reuse, DISK),
        (Backend::Shadow, 1, RAM_BYTES, DISK, CacheMode::Reuse),
    ] {
        let first = cached(Backend::Shadow, VARIANTS[1], DISK, &[]);
        let plan = Machine::services(VARIANTS[plan].plan(), Some(services));
        let result = FlatVm::managed(
            backend,
            &plan,
            bytes as usize,
            cache,
            Some(first.vm.freeze().unwrap()),
        );
        assert!(matches!(result, Err(e) if e.contains("incompatible")));
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn retained_and_local_versions_follow_the_current_mapping() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    for backend in BACKENDS {
        let words = [0xe3a0_702a, 0xe12f_ff12]; // MOV r7,#42; BX r2
        let mut first = cached(backend, VARIANTS[1], DISK, &words);
        warm(&mut first, ENTRY);
        let mut m = restart(first, &[]);
        let before = m.vm.partition().frozen().unwrap().bytes().to_vec();
        // The new physical page can hold the original block or one with
        // a different final instruction. Evict L1 before every probe.
        let alias = ENTRY + 0x4000;
        put(&mut m, alias, &[0xeaff_fffe]);
        for (section, tail, expected, local, retained) in [
            (0x10_0c12, 0xe12f_ff12, 0x5000, 0, 1),
            (0x10_0c12, 0xe12f_ff11, 0x6000, 0, 1),
            (0x10_0c12, 0xe12f_ff11, 0x6000, 1, 1),
            (0x10_0c12, 0xe12f_ff12, 0x5000, 1, 2),
            (0x10_0c32, 0xe12f_ff12, 12, 1, 2), // domain revoked
            (RAM_BYTES | 0xc12, 0xe12f_ff12, 12, 1, 2), // frozen L2
            ((RAM_BYTES + (32 << 20)) | 0xc12, 0xe12f_ff12, 12, 1, 2), // local L2
        ] {
            warm(&mut m, alias);
            put(&mut m, 0x4000, &[section]);
            put(&mut m, 0x10_0000 + ENTRY, &[words[0], tail]);
            let c = context(&mut m.vm);
            c.sys = System::initial();
            c.sys.cp.c1 |= 1;
            c.sys.cp.ttbr = 0x4000;
            c.sys.cp.domains = 1;
            c.cpu.r[1..3].copy_from_slice(&[0x6000, 0x5000]);
            c.cpu.r[7] = 0;
            let aborts = c.board.prefetch_aborts;
            m.vm.prepare(ENTRY.into(), 1).unwrap();
            assert_eq!(run_until_event(&mut m), BUDGET);
            let c = context(&mut m.vm);
            assert_eq!(
                (c.exec.key, c.reuse.hits, c.retained.hits),
                (expected, local, retained)
            );
            assert_eq!(c.board.prefetch_aborts - aborts, u64::from(expected == 12));
            assert_eq!(c.cpu.r[7], if expected == 12 { 0 } else { 42 });
        }
        let c = context(&mut m.vm);
        assert_eq!(
            (c.reuse.changed, c.retained.changed, c.retained.denied),
            (1, 1, 3)
        );
        assert_eq!(m.translations, 8); // seven L1 evictions and one changed block
        assert!(m.vm.partition().frozen().unwrap().bytes() == before);
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn retained_arm_and_thumb_survive_local_collisions_and_recycling() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let collisions: Vec<_> = (1..RAM_BYTES / 4)
        .map(|n| 4 * n)
        .filter(|&pc| pc != ENTRY && CachedBlock::slot(pc) == CachedBlock::slot(ENTRY))
        .take(5)
        .collect();
    for backend in BACKENDS {
        let words = [0xe3a0_202a, 0xe12f_ff11];
        let mut first = cached(backend, VARIANTS[1], DISK, &words);
        warm(&mut first, ENTRY);
        warm(&mut first, ENTRY | 1);
        let mut m = restart(first, &words);
        let before = m.vm.partition().frozen().unwrap().bytes().to_vec();
        for &pc in &collisions {
            put(&mut m, pc, &[0xeaff_fffe]);
            warm(&mut m, pc);
        }
        assert_eq!(m.vm.cache.replacements, 1);
        for exhaust in [None, Some(true), Some(false)] {
            if let Some(code) = exhaust {
                m.vm.cache.exhaust(code);
                warm(&mut m, collisions[0]);
            }
            context(&mut m.vm).cpu.r[1] = ENTRY | 1;
            m.vm.prepare(ENTRY.into(), 2).unwrap();
            assert_eq!(m.vm.run().unwrap(), BUDGET);
            let c = context(&mut m.vm);
            assert_eq!((c.cpu.r[0], c.cpu.r[2]), (42, 42));
            assert_eq!(c.retained.hits, c.board.ticks);
        }
        assert_eq!(context(&mut m.vm).retained.hits, 6);
        assert_eq!((m.vm.cache.flushes, m.vm.cache.source_flushes), (2, 1));
        assert!(m.vm.partition().frozen().unwrap().bytes() == before);
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn split_thumb_calls_are_translated_anew_after_reboot() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let key = ENTRY + 1023;
    for backend in BACKENDS {
        let mut m = cached(backend, VARIANTS[1], DISK, &[]);
        for suffix in [0xf801, 0xf802] {
            if suffix == 0xf802 {
                m = restart(m, &[]);
            }
            put(&mut m, ENTRY + 1020, &[0xf000_0000, suffix]);
            m.vm.prepare(key.into(), 1).unwrap();
            assert_eq!(run_until_event(&mut m), BUDGET);
            assert_eq!(m.translations, 1);
            assert_eq!(m.vm.cache.occupancy().entries, 0);
            let c = context(&mut m.vm);
            assert_eq!(c.retained.hits, 0);
            assert_eq!(c.exec.key, u64::from(key + 4 + 2 * (suffix & 0x7ff)));
        }
    }
}
