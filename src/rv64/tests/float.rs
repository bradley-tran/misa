use super::super::float::execute;
use super::*;

#[test]
fn float_image_and_interpreter() {
    assert_eq!(u32::from_le_bytes(FLOAT[48..52].try_into().unwrap()), 5);
    let image = Image::load(FLOAT).unwrap();
    assert_eq!(image.entry, ENTRY);
    let mut r = Reference::new(&image);
    let mut operations = BTreeSet::new();
    for _ in 0..128 {
        let stop = r.step().err();
        let w = r.word.unwrap();
        if w & 127 == 0x53 {
            operations.insert(w >> 25);
        }
        if let Some(stop) = stop {
            assert_eq!(stop, Stop::Result(FLOAT_RESULT));
            // FMUL.S, FADD.S, FCVT.D.S, FMUL.D and FCVT.L.D.
            assert!(operations.is_superset(&BTreeSet::from([8, 0, 0x21, 9, 0x61])));
            assert_eq!(r.fcsr, 0);
            return;
        }
    }
    panic!("floating-point fixture failed to terminate");
}

#[test]
fn elf_float_abi_does_not_gate_instructions_or_alignment() {
    for flags in 0u8..=5 {
        // FMV.W.X f0,x0 is valid in every calling convention.
        let mut data = ELF.to_vec();
        data[48] = flags;
        data[4096..4100].copy_from_slice(&0xf000_0053u32.to_le_bytes());
        let image = Image::load(&data).unwrap();
        assert_eq!(image.rvc, flags & 1 != 0);
        let mut r = Reference::new(&image);
        r.step().unwrap();
        assert_eq!(r.f[0], 0xffff_ffff_0000_0000);
        data[24..32].copy_from_slice(&(ENTRY + 2).to_le_bytes());
        assert_eq!(Image::load(&data).is_ok(), image.rvc);
    }
}

fn instruction(top: u32, rs2: u32, mode: u32) -> u32 {
    top << 25 | rs2 << 20 | 1 << 15 | mode << 12 | 4 << 7 | 0x53
}

fn fused(op: u32, fmt: u32, mode: u32) -> u32 {
    3 << 27 | fmt << 25 | 2 << 20 | 1 << 15 | mode << 12 | 4 << 7 | op
}

fn compare(r: &mut Reference, word: u32, args: [u64; 3], frm: u32) {
    let mut c = sv39::Context::default();
    c.f[1..4].copy_from_slice(&args);
    c.x[1] = args[0];
    c.fcsr = frm << 5;
    r.f = c.f;
    r.x = c.x;
    r.fcsr = c.fcsr;
    let expected = r.standard(word.into(), ENTRY + 4);
    let actual = execute(&mut c, word);
    assert_eq!(actual.is_some(), expected.is_ok(), "encoding {word:08x}");
    assert_eq!(
        (c.f[4], c.x[4], c.fcsr),
        (r.f[4], r.x[4], r.fcsr),
        "word {word:08x} frm {frm} operands {args:016x?}"
    );
}

#[test]
fn arithmetic_against_independent_fpu() {
    let mut r = Reference::new(&Builder::default().finish(ENTRY, false));
    let mut seed = 0x1234_5678_9abc_def0u64;
    let mut random = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for fmt in 0..=1 {
        let edge: &[u64] = if fmt == 0 {
            &[
                0,
                0x8000_0000,
                1,
                0x7f_ffff,
                0x80_0000,
                0x3f00_0000,
                0x3f80_0000,
                0xbf80_0000,
                0x7f7f_ffff,
                0x7f80_0000,
                0xff80_0000,
                0x7fc0_0001,
                0xff80_1234,
                0x4f00_0000,
                0x5f80_0000,
                0x3380_0000,
            ]
        } else {
            &[
                0,
                1 << 63,
                1,
                (1 << 52) - 1,
                1 << 52,
                0x3fe0_0000_0000_0000,
                0x3ff0_0000_0000_0000,
                0xbff0_0000_0000_0000,
                0x7fef_ffff_ffff_ffff,
                0x7ff0_0000_0000_0000,
                0xfff0_0000_0000_0000,
                0x7ff8_0000_0000_0001,
                0xfff0_0000_0000_1234,
                0x41e0_0000_0000_0000,
                0x43f0_0000_0000_0000,
                0x3ca0_0000_0000_0000,
            ]
        };
        let boxed = |v| {
            if fmt == 0 {
                v | 0xffff_ffff_0000_0000
            } else {
                v
            }
        };
        for index in 0..4096 {
            let args = if index < edge.len() * edge.len() {
                [
                    edge[index / edge.len()],
                    edge[index % edge.len()],
                    edge[(index / edge.len() + index) % edge.len()],
                ]
            } else {
                [random(), random(), random()]
            };
            let values = args.map(boxed);
            let mut check = |word, v, frm| compare(&mut r, word, v, frm);
            for mode in 0..=4 {
                let rm = if index % 2 == 0 { mode } else { 7 };
                let frm = if rm == 7 { mode } else { 6 };
                for top in [0, 4, 8, 12] {
                    check(instruction(top + fmt, 2, rm), values, frm);
                }
                for op in [0x43, 0x47, 0x4b, 0x4f] {
                    check(fused(op, fmt, rm), values, frm);
                }
                check(instruction(0x2c + fmt, 0, rm), values, frm);
                check(instruction(0x21 - fmt, fmt, rm), values, frm);
                for kind in 0..4 {
                    check(instruction(0x60 + fmt, kind, rm), values, frm);
                    check(instruction(0x68 + fmt, kind, rm), args, frm);
                }
            }
            for mode in 0..3 {
                check(instruction(0x10 + fmt, 2, mode), values, 5);
                check(instruction(0x50 + fmt, 2, mode), values, 5);
                if mode < 2 {
                    check(instruction(0x14 + fmt, 2, mode), values, 5);
                    check(instruction(0x70 + fmt, 0, mode), values, 5);
                }
            }
            check(instruction(0x78 + fmt, 0, 0), args, 0);
        }
    }
}

#[test]
fn rounding_nan_boxing_and_sticky_flags() {
    let mut c = sv39::Context::default();
    let mut run = |w, a, b, d| {
        c.f[1..4].copy_from_slice(&[a, b, d]);
        execute(&mut c, w).unwrap();
        (c.f[4], c.x[4], c.fcsr)
    };
    let one = 0xffff_ffff_3f80_0000;
    let two = 0xffff_ffff_4000_0000;
    let zero = 0xffff_ffff_0000_0000;
    let nan = 0xffff_ffff_7fc0_0000;
    let inf = 0xffff_ffff_7f80_0000;
    let half_ulp = 0xffff_ffff_3380_0000;
    assert_eq!(run(instruction(0, 2, 0), 0x3f80_0000, one, 0), (nan, 0, 0));
    assert_eq!(
        run(instruction(0x70, 0, 0), 0x8000_0001, 0, 0).1,
        0xffff_ffff_8000_0001
    );
    assert_eq!(run(instruction(0x10, 2, 0), nan + 42, one, 0).0, nan + 42);
    assert_eq!(run(instruction(0, 2, 0), one, half_ulp, 0).0, one);
    assert_eq!(run(instruction(0, 2, 4), one, half_ulp, 0).0, one + 1);
    // Fused (1+2^-23)(1-2^-23)-1 is exactly -2^-46.
    assert_eq!(
        run(fused(0x47, 0, 0), one + 1, one - 2, one).0,
        0xffff_ffff_a880_0000
    );
    assert_eq!(run(instruction(12, 2, 0), one, zero, 0).2, 9);
    assert_eq!(run(instruction(8, 2, 0), inf - 1, two, 0).2, 13);
    assert_eq!(run(instruction(12, 2, 0), zero + 1, two, 0).2, 15);
    assert_eq!(run(fused(0x43, 0, 0), zero, inf, nan).2, 31);
    assert_eq!(run(instruction(0x60, 1, 0), nan, 0, 0).1, u64::MAX);
}

#[test]
fn double_classification_uses_the_full_exponent() {
    let mut c = sv39::Context::default();
    for (class, bits) in [
        0xfff0_0000_0000_0000,
        0x8ff0_0000_0000_0000,
        (1 << 63) | 1,
        1 << 63,
        0,
        1,
        0x0ff0_0000_0000_0000,
        0x7ff0_0000_0000_0000,
        0x7ff0_0000_0000_0001,
        0x7ff8_0000_0000_0000,
    ]
    .into_iter()
    .enumerate()
    {
        c.f[1] = bits;
        execute(&mut c, instruction(0x71, 0, 1)).unwrap();
        assert_eq!((c.x[4], c.fcsr), (1 << class, 0));
    }
}

#[test]
fn reserved_rounding_and_csr_writes() {
    let mut c = sv39::Context::default();
    for frm in 5..=7 {
        let set = (2 << 20) | (frm << 15) | 0x5073; // csrwi frm
        execute(&mut c, set).unwrap();
        for w in [
            instruction(0, 2, 7),
            instruction(0x21, 0, 7),
            fused(0x4f, 1, 7),
            instruction(4, 2, 6),
        ] {
            assert_eq!(execute(&mut c, w), None);
            assert_eq!((c.fcsr, c.f[4]), (frm << 5, 0));
        }
    }
    // An unsupported CSR must trap even with both source and result suppressed.
    for addr in [0, 4, 0x100, 0xc00] {
        for op in [1, 2, 3, 5, 6, 7] {
            assert_eq!(execute(&mut c, addr << 20 | op << 12 | 0x73), None);
            assert_eq!(c.fcsr, 7 << 5);
        }
    }
}
