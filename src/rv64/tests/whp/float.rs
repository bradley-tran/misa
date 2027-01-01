use super::*;

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn compiled_float() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    check(&Image::load(FLOAT).unwrap(), &[], Done(FLOAT_RESULT));
}

fn fp(top: u32, f: u32, rd: u32, a: u32, b: u32) -> u32 {
    i(0x53, f, rd, a, (top * 32 + b) as i32)
}

fn csr(addr: i32, op: u32, rd: u32, src: u32) -> u32 {
    i(0x73, op, rd, src, addr)
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn arithmetic_conversions_and_fused_signs() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    for fmt in 0..=1 {
        let mut words = vec![
            fp(0x78 + fmt, 0, 0, 3, 0),
            fp(0x78 + fmt, 0, 1, 4, 0),
            fp(0x78 + fmt, 0, 2, 5, 0),
            csr(2, 5, 0, 4),
        ];
        for (top, mode) in [(0, 7), (4, 1), (8, 2), (12, 3), (0x2c, 4)] {
            words.push(fp(top + fmt, mode, 3, 1, 0));
        }
        for op in [0x43, 0x47, 0x4b, 0x4f] {
            words.push(2 << 27 | fmt << 25 | 1 << 20 | 7 << 12 | 4 << 7 | op);
        }
        for mode in 0..3 {
            words.push(fp(0x10 + fmt, mode, 5, 0, 1));
            words.push(fp(0x50 + fmt, mode, 6, 0, 1));
            if mode < 2 {
                words.push(fp(0x14 + fmt, mode, 7, 0, 1));
            }
        }
        for kind in 0..4 {
            words.push(fp(0x60 + fmt, 7, 8, 0, kind));
            words.push(fp(0x68 + fmt, 0, 9, 3, kind));
        }
        words.extend([
            fp(0x21 - fmt, 0, 10, 0, fmt),
            fp(0x70 + fmt, 0, 11, 0, 0),
            fp(0x70 + fmt, 1, 12, 2, 0),
            fp(0x50 + fmt, 1, 0, 2, 0), // x0 still accrues flags
            fp(fmt, 0, 0, 0, 1),        // fd == fs1 == f0
            END,
        ]);
        let args = if fmt == 0 {
            [0xc050_0000, 0x4020_0000, 0x7f80_1234]
        } else {
            [
                0xc00a_0000_0000_0000,
                0x4004_0000_0000_0000,
                0x7ff0_0000_0000_1234,
            ]
        };
        let p = image(ENTRY, &words, &[]);
        let r = check(
            &p,
            &[(3, args[0]), (4, args[1]), (5, args[2])],
            Trap(3, ENTRY + 4 * (words.len() - 1) as u64),
        );
        assert_eq!(r.x[12], 1 << 8);
        assert_eq!(r.fcsr & 16, 16);
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn csr_aliases_and_dynamic_rounding_on_a_cache_hit() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let words = [
        csr(3, 1, 3, 3),  // swap fcsr and x3, ignore high bits
        csr(1, 3, 5, 6),  // clear a subset of flags
        csr(1, 2, 7, 0),  // read
        csr(1, 6, 8, 3),  // set immediate
        csr(1, 7, 9, 1),  // clear immediate
        csr(2, 5, 10, 0), // replace reserved frm
        csr(3, 2, 11, 0),
        csr(3, 1, 0, 0), // write zero
        END,
    ];
    let r = check(
        &image(ENTRY, &words, &[]),
        &[(3, u64::MAX), (6, 15)],
        Trap(3, ENTRY + 32),
    );
    assert_eq!(r.x[3], 0);
    assert_eq!(&r.x[7..12], &[16, 16, 19, 7, 18]);
    assert_eq!(r.fcsr, 0);

    // Visit the exact same block twice, first RNE then RUP.
    let words = [
        fp(0x79, 0, 1, 3, 0),
        0x0040_006f, // j +4
        csr(2, 1, 0, 4),
        fp(0x61, 7, 5, 1, 2),
        0x0053_0333, // add x6,x6,x5
        i(0x13, 0, 4, 4, 3),
        0xfe72_18e3, // bne x4,x7,-16
        END,
    ];
    let p = image(ENTRY, &words, &[]);
    let r = check(&p, &[(3, 42.25f64.to_bits()), (7, 6)], Trap(3, ENTRY + 28));
    assert_eq!((r.x[6], r.fcsr), (85, 0x61));
    for backend in Backend::ALL {
        let mut m = Machine::new(&p, backend).unwrap();
        m.ctx().x[3] = 42.25f64.to_bits();
        m.ctx().x[7] = 6;
        m.ctx().exec.left = 3;
        assert_eq!(m.execute(BLOCK_WORDS).unwrap(), Stop::Budget);
        assert_eq!(
            (m.ctx().exec.key, m.ctx().x[6], m.ctx().fcsr),
            (ENTRY + 28, 85, 0x61)
        );
        assert_eq!((m.translations, m.returns), (2, 3));
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn illegal_encodings_preserve_state_and_trap_precisely() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    for bad in [
        fp(0, 5, 1, 1, 1),
        fp(0x21, 6, 1, 1, 0),
        fp(0x69, 7, 1, 1, 1),
        fp(0x2d, 0, 1, 1, 2),
        fp(0x60, 0, 1, 1, 4),
        fp(0x11, 3, 1, 1, 1),
        fp(0x70, 0, 1, 1, 1),
        fp(0x20, 0, 1, 1, 0),
        0x0600_0043,
        csr(3, 4, 1, 1),
        csr(0xc00, 2, 1, 0),
        csr(0x100, 1, 0, 0),
        i(7, 1, 1, 1, 0),
        store(4, 1, 1) | 4,
    ] {
        let words = [csr(2, 5, 0, 7), csr(1, 5, 0, 5), fp(0x78, 0, 1, 1, 0), bad];
        let r = check(&image(ENTRY, &words, &[]), &[(1, 42)], Trap(2, bad.into()));
        assert_eq!(
            (r.pc, r.fcsr, r.x[1], r.f[1]),
            (ENTRY + 12, 229, 42, 0xffff_ffff_0000_002a)
        );
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn transfers_boxing_first_dirty_store_and_reservations() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let value = 0x0123_4567_ff80_0042u64;
    let data = value.to_le_bytes();
    let pages = [(HIGH_HALF, R | W, &data[..])];
    let words = [
        i(7, 3, 0, 3, 0),      // malformed single box
        fp(0x70, 1, 10, 0, 0), // FCLASS.S sees quiet NaN
        fp(0x70, 0, 11, 0, 0), // FMV.X.W preserves the payload
        store(2, 4, 0) | 4,
        i(7, 2, 1, 4, 0),
        fp(0x70, 1, 12, 1, 0), // FLW boxed a signaling NaN
        store(3, 5, 1) | 4,
        i(3, 3, 13, 5, 0),
        END,
    ];
    let p = image(ENTRY, &words, &pages);
    let r = check(
        &p,
        &[(3, HIGH_HALF), (4, HIGH_HALF + 4), (5, HIGH_HALF + 8)],
        Trap(3, ENTRY + 32),
    );
    assert_eq!(
        &r.x[10..14],
        &[512, 0xffff_ffff_ff80_0042, 256, 0xffff_ffff_ff80_0042]
    );
    assert_eq!(r.fcsr, 0);
    assert_eq!(r.ram[leaf(&r.ram, HIGH_HALF)] & 0xc0, 0xc0);
    for (word, result) in [
        (store(2, 3, 0) | 4, 1),
        (store(3, 3, 0) | 4, 1),
        (i(7, 3, 0, 3, 0), 0),
        (fp(1, 0, 0, 0, 0), 0),
    ] {
        let p = image(
            ENTRY,
            &[amo(2, 3, 0, 3, 0), word, amo(3, 3, 10, 3, 0), 0x73],
            &pages,
        );
        check(
            &p,
            &[(3, HIGH_HALF), (17, RESULT_CALL.into())],
            Done(result),
        );
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn memory_faults_and_compressed_double_transfers() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let raw = 0x7ff0_0000_1234_5678u64;
    let data = raw.to_le_bytes();
    let pages = [(HIGH_HALF, R | W, &data[..]), (SP - 4096, R | W, &[][..])];
    let code = [
        0x2000, 0xbfa2, 0x307e, 0xa002,
        0x2782, // fld f8 / fsdsp / fldsp f0 / fsdsp / fldsp f15
        0xbc7c, 0x3c64, 0x9002, // fsd f15,248(s0) / fld f9,248(s0) / break
    ];
    let p = program(
        ENTRY + 2,
        object::pod::bytes_of_slice::<u16>(&code),
        true,
        &pages,
    );
    let r = check(&p, &[(8, HIGH_HALF), (2, SP - 512)], Trap(3, ENTRY + 16));
    for n in [0, 8, 9, 15] {
        assert_eq!(r.f[n], raw);
    }
    for (word, va, cause) in [
        (i(7, 2, 1, 3, 0), HIGH_HALF + 2, 4),
        (store(3, 3, 1) | 4, HIGH_HALF + 4, 6),
        (store(2, 3, 1) | 4, HIGH_HALF, 15),
        (i(7, 3, 1, 3, 0), ENTRY, 13),
        (i(7, 3, 1, 3, 0), DATA_VA + WINDOW, 13),
    ] {
        let p = image(
            ENTRY,
            &[fp(0x79, 0, 1, 4, 0), word],
            &[(HIGH_HALF, R, &data)],
        );
        let r = check(&p, &[(3, va), (4, raw)], Trap(cause, va));
        assert_eq!((r.pc, r.f[1]), (ENTRY + 4, raw));
    }
    for (h, cause) in [(0x2000u16, 13), (0xa000, 15)] {
        let p = program(ENTRY, &h.to_le_bytes(), true, &[]);
        check(&p, &[(8, HIGH_HALF)], Trap(cause, HIGH_HALF));
    }
}
