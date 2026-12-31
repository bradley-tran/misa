use super::*;

#[test]
fn section_pairs_require_two_aligned_consecutive_authorized_ram_sections() {
    let mut sys = arm::System::initial();
    sys.cp.c1 |= 1;
    sys.cp.domains = 1;
    sys.control = arm::USR;
    let mut ram = vec![0u32; RAM_SIZE / 4];
    ram[4094] = 0x200812;
    ram[4095] = 0x300812;
    let expected = Some(mmu::Mapping {
        pa: 2 << 20,
        writable: false,
    });
    for va in [0xffe00000, 0xffefffff, 0xfff00000, u32::MAX] {
        assert_eq!(mmu::section_pair(&ram, &sys, va), expected);
    }
    for desc in [
        0, 0x300811, 0x300813, 0x300412, 0x300c12, 0x300832, 0x100812, 0x400812,
    ] {
        ram[4095] = desc;
        assert_eq!(mmu::section_pair(&ram, &sys, u32::MAX), None);
    }
    // A privileged client can write with AP=2 or AP=3.
    sys.control = arm::SVC;
    ram[4095] = 0x300c12;
    assert!(mmu::section_pair(&ram, &sys, u32::MAX).unwrap().writable);
    assert!(mmu::section_pair(&ram[..ram.len() - 1], &sys, u32::MAX).is_none());
    for base in [1 << 20, arm::board::SYS] {
        ram[4094] = base | 0xc12;
        ram[4095] = (base + (1 << 20)) | 0xc12;
        assert!(mmu::section_pair(&ram, &sys, u32::MAX).is_none());
    }
    sys.cp.c1 &= !1;
    assert!(mmu::section_pair(&ram, &sys, 0).is_none());
}

#[test]
#[ignore = "requires WHP"]
fn inactive_large_mapping_is_revoked_before_ttbr_reuse() {
    for maintenance in [0xee081f37, 0xee081f15, 0xee081f36, 0xee035f10, 0xee016f10] {
        let mut case = Case::paged(&[
            0xe5910000,  // touch the upper half of the pair through A
            0xee022f10,  // switch to B
            0xe5834000,  // replace the upper descriptor in inactive A
            maintenance, // all or by address, or c3 / c1 write
            0xee028f10,  // return to A
            0xe5910000,
            SVC,
        ]);
        case.cpu.r[1..7].copy_from_slice(&[
            USER + 0x100000,
            0xc000,
            0x5004,
            0x100c12,
            5,
            case.sys.cp.c1,
        ]);
        case.cpu.r[8] = 0x4000;
        code(&mut case.image, 0x5000, &[0x200c12, 0x300c12]);
        code(&mut case.image, 0xc000, &[0xc12]);
        code(&mut case.image, 0x300000, &[99]);
        code(&mut case.image, 0x100000, &[43]);
        case.check(RESULT);
        let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
        let mut m = case.with_policy(Backend::Shadow, VARIANTS[1], Policy::Large);
        assert_eq!(m.execute(BLOCK_WORDS).unwrap(), RESULT);
        let s = context(&mut m.vm).mapping;
        assert_eq!((s.large, s.invalidations, s.switches), (1, 1, 1));
        assert_eq!(m.returns, m.translations + 1);
    }
}

#[test]
#[ignore = "requires WHP"]
fn mmu_toggle_cannot_keep_translated_or_identity_aliases() {
    let mut case = Case::paged(&[
        0xe5910000, 0xee012f10, // load through MMU then disable
        0xe5914000, 0xee013f10, // load identity then enable
        0xe5915000, 0xe0840005, SVC,
    ]);
    case.cpu.r[1] = 0x20_0000;
    case.cpu.r[2] = case.sys.cp.c1 & !1;
    case.cpu.r[3] = case.sys.cp.c1;
    code(&mut case.image, 0x4008, &[0x100c12]);
    code(&mut case.image, 0x100000, &[40]);
    code(&mut case.image, 0x200000, &[3]);
    case.check(RESULT);
}

#[test]
#[ignore = "requires WHP"]
fn writable_alias_in_another_root_changes_the_next_call() {
    let mut case = Case::paged(&[
        0xe5916000, 0xe12fff31, // warm A's data and call its code
        0xee022f10, 0xe5814000, // B patches the function
        0xee071f35, 0xee023f10, // invalidate by MVA and return to A
        0xe12fff31, SVC,
    ]);
    case.cpu.r[2..5].copy_from_slice(&[0xc000, 0x4000, 0xe2800001]);
    code(&mut case.image, 0x5000, &[0x200c12, 0x300c12]);
    code(&mut case.image, 0xc000, &[0xc12]);
    code(&mut case.image, 0xd000, &[0x200c12, 0x300c12]);
    code(&mut case.image, 0x200000, &[0xe3a0002a, 0xe12fff1e]);
    case.check(RESULT);
}

#[test]
#[ignore = "requires WHP"]
fn svc_revokes_the_inactive_user_roots_write_access() {
    let mut case = Case::paged(&[
        0xe5910000, 0xef000001, // load a writable page, enter SVC
        0xe5812000, 0xe3a00000, SVC,
    ]);
    case.sys.control = arm::USR;
    case.cpu.r[2..4].copy_from_slice(&[0x200812, 0x5000]);
    code(&mut case.image, 0x5000, &[0x200c12, 0x300c12]);
    code(&mut case.image, 0x200000, &[43]);
    code(&mut case.image, 8, &[0xea00007c]); // branch to 0x200
    code(
        &mut case.image,
        0x200,
        &[0xe5832000, 0xee081f37, 0xe1b0f00e],
    );
    let cp = case.check(RESULT).system.unwrap().cp;
    assert_eq!((cp.far, cp.dfsr), (USER, 13));
}

#[test]
#[ignore = "requires WHP"]
fn large_user_mapping_preserves_write_faults_and_privileged_alias_checks() {
    let mut case = Case::paged(&[
        0xe5910000, // privileged load warm
        0xe4a12004, // STRT must not consume the cached write permission
        0xe3a00000, SVC,
    ]);
    code(&mut case.image, 0x5000, &[0x200812, 0x300812]);
    code(&mut case.image, 0x200000, &[43]);
    let e = case.check(RESULT);
    assert_eq!(e.system.unwrap().cp.dfsr, 13);
    case.sys.control = arm::USR;
    code(&mut case.image, 0x1004, &[0xe5832000]); // ordinary store to end of pair
    case.cpu.r[3] = USER + 0x1ffffc;
    let e = case.check(RESULT);
    let cp = e.system.unwrap().cp;
    assert_eq!((cp.dfsr, cp.far), (13, USER + 0x1ffffc));
}

#[test]
#[ignore = "requires WHP"]
fn lru_reclaims_only_the_oldest_root_and_rebinds_zeroed_tables() {
    // Touch A..H, refresh A, replace B with I, hit A and fault on B again.
    let mut words = Vec::new();
    for n in [1, 2, 3, 4, 5, 6, 7, 8, 1, 9, 1, 2] {
        words.push(0xe3a02900 | n); // MOV r2,#n << 14
        words.push(0xee022f10);
        words.push(0xe5910000);
    }
    words.push(SVC);
    let mut case = Case::paged(&words);
    for n in 1..=9 {
        code(&mut case.image, n * 0x4000, &[0xc12]);
        code(
            &mut case.image,
            n * 0x4000 + 0x1000,
            &[if n == 2 { 0x100c12 } else { 0x200c12 }],
        );
    }
    code(&mut case.image, 0x100000, &[43]);
    code(&mut case.image, 0x200000, &[99]);
    case.check(RESULT);
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let mut m = case.with_policy(Backend::Shadow, VARIANTS[1], Policy::Retained);
    assert_eq!(m.execute(BLOCK_WORDS).unwrap(), RESULT);
    let s = context(&mut m.vm).mapping;
    assert_eq!(
        (s.hits, s.misses, s.evictions, s.peak_tables),
        (2, 10, 2, 8)
    );
    assert_eq!(m.vm.context().refills, 10);
}

#[test]
#[ignore = "requires WHP"]
fn full_leaf_pool_resets_then_refills_the_active_root() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    // Map all 2048 even sections to one RAM page. A distinct second root
    // needs a 2049th leaf and must not see the old value for VA zero.
    let mut case = Case::paged(&[
        0xe5910000, 0xe0811002, 0xe2533001, 0x1afffffb, 0xee024f10, 0xe5910000, SVC,
    ]);
    case.cpu.r[1..5].copy_from_slice(&[0, 2 << 20, 2048, 0xc000]);
    for i in 0..2048 {
        code(&mut case.image, 0x4000 + i * 8, &[0xc12]);
    }
    code(&mut case.image, 0xc000, &[0x100c12]);
    code(&mut case.image, 0x101014, &[0xe5910000, SVC]);
    code(&mut case.image, 0x100000, &[43]);
    for policy in [Policy::Retained, Policy::Large] {
        let mut m = case.with_policy(Backend::Shadow, VARIANTS[4], policy);
        assert_eq!(m.execute(BLOCK_WORDS).unwrap(), RESULT);
        let s = context(&mut m.vm).mapping;
        assert_eq!((s.exhausted, s.peak_tables), (1, 2048));
        assert_eq!(m.vm.context().refills, 2049);
        assert_eq!(m.returns, m.translations + 1);
    }
}
