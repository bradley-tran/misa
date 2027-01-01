use super::*;

const BREAK: u16 = 0x9002;

fn mixed(pc: u64, code: &[u16], pages: &[(u64, u64, &[u8])]) -> Image {
    program(pc, object::pod::bytes_of_slice(code), true, pages)
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn compiled_compressed_atomics() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    check(&Image::load(COMPRESSED).unwrap(), &[], Done(ATOMIC_RESULT));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn arithmetic_hints_and_illegal_encodings() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let code = [
        0x0001, 0x0005, 0x4005, 0x6005, 0x8006, 0x9006, // NOP and hints
        0x5501, 0x057d, 0x2501, // li a0,-32 / addi a0,31 / sext.w a0
        0x75fd, 0x15fe, // lui a1,-1 / slli a1,63
        0x95fd, 0x917d, 0x997d, // srai a1,63 / srli a0,63 / andi a0,-1
        0x8c05, 0x8c25, 0x8c45, 0x8c65, // sub, xor, or, and s0,s1
        0x9c05, 0x9c25, // subw, addw s0,s1
        0x8622, 0x9626, // mv a2,s0 / add a2,s1
        BREAK,
    ];
    let pc = HIGH_HALF + 2;
    check(
        &mixed(pc, &code, &[]),
        &[(8, 0x8000_0000), (9, 0x7fff_ffff)],
        Trap(3, pc + 2 * (code.len() - 1) as u64),
    );
    for h in [0, 0x2001, 0x6101, 0x9c41, 0x4002, 0x6002, 0x8002] {
        let r = check(
            &mixed(pc, &[0x0505, h, 0xffff], &[]),
            &[],
            Trap(2, h.into()),
        );
        assert_eq!((r.pc, r.x[10]), (pc + 2, 1));
    }
    check(
        &mixed(pc, &[0xffff, 0xffff], &[]),
        &[],
        Trap(2, 0xffff_ffff),
    );
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn stack_and_register_relative_transfers() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let code = [
        0x7101, // addi16sp -512
        0xffaa, 0x75fe, // sdsp a0,504 / ldsp a1,504
        0xdfaa, 0x567e, // swsp a0,252 / lwsp a2,252
        0x0040, 0x0024, // addi4spn s0,4 / addi4spn s1,8
        0xdc68, 0x5c74, // sw a0,124(s0) / lw a3,124(s0)
        0xfce8, 0x7cf8, // sd a0,248(s1) / ld a4,248(s1)
        BREAK,
    ];
    let value = 0x0123_4567_8000_002a;
    let word = value as i32 as u64;
    let r = check(
        &mixed(ENTRY, &code, &[(SP - 4096, R | W, &[])]),
        &[(10, value)],
        Trap(3, ENTRY + 22),
    );
    assert_eq!(r.x[2], SP - 512);
    assert_eq!(&r.x[11..15], &[value, word, word, value]);
    for (h, addr, cause) in [
        (0x6008, HIGH_HALF + 4, 4),
        (0xe008, HIGH_HALF + 2, 6),
        (0x6008, ENTRY, 13),
        (0xe008, HIGH_HALF, 15),
    ] {
        let p = mixed(ENTRY, &[0x0001, h], &[(HIGH_HALF, R, &[9])]);
        let r = check(&p, &[(8, addr), (10, value)], Trap(cause, addr));
        assert_eq!((r.pc, r.x[10]), (ENTRY + 2, value));
    }
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn calls_branches_and_adjacent_dispatch_keys() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    // JALR reads ra before replacing it. The return PC and original call
    // share a dispatch slot but must never select each other's code.
    let pc = HIGH_HALF;
    let p = mixed(pc, &[0x9082, BREAK, 0, 0x8082], &[]);
    let r = check(&p, &[(1, pc + 7)], Trap(3, pc + 2));
    assert_eq!(r.x[1], pc + 2);
    for call in [[0x00ef, 0x0080], [0x80e7, 0x0001]] {
        // jal +8 / jalr ra,0(gp)
        let p = mixed(pc, &[1, call[0], call[1], BREAK, 0, 0x8082], &[]);
        let r = check(&p, &[(3, pc + 11)], Trap(3, pc + 6));
        assert_eq!(r.x[1], pc + 6);
    }
    let code = [
        0x450d, 0x157d, 0xfd7d, // li a0,3 / addi a0,-1 / bnez a0,-2
        0xc111, 0, // beqz a0,+4
        0xa011, 0, // j +4
        0x0363, 0x0000, 0, // beq zero,zero,+6
        BREAK,
    ];
    let r = check(&mixed(pc, &code, &[]), &[], Trap(3, pc + 20));
    assert_eq!(r.x[10], 0);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn split_fetch_permissions_and_precise_faults() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let next = ENTRY + 4096;
    let pc = next - 4;
    // ADDI starts at offset 4094 and finishes on a nonadjacent frame.
    let mut p = mixed(
        pc,
        &[0x0505, 0x0513],
        &[(next, X, &[]), (HIGH_HALF, X, &[0x95, 2, 2, 0x90])],
    );
    let tail = leaf(&p.ram, next);
    p.ram[tail] = p.ram[leaf(&p.ram, HIGH_HALF)];
    let r = check(&p, &[], Trap(3, next + 2));
    assert_eq!(r.x[10], 42);
    assert_eq!(r.ram[tail] & 0xc0, 0x40);
    for (pte, cause) in [
        (0, 12),
        ((p.ram[tail] & !X) | R, 12),
        (V | X | (1 << 40), 1),
    ] {
        p.ram[tail] = pte;
        let r = check(&p, &[], Trap(cause, next));
        assert_eq!((r.pc, r.x[10], r.ram[tail]), (next - 2, 1, pte));
    }
    // No speculative second walk when an earlier load traps or the final
    // halfword is itself a complete instruction.
    for (code, stop) in [
        ([0x6008, 0x0513], Trap(13, 0)),
        ([1, BREAK], Trap(3, next - 2)),
    ] {
        let p = mixed(pc, &code, &[(next, X, &[])]);
        let r = check(&p, &[], stop);
        assert_eq!(r.ram[leaf(&r.ram, next)] & 0x40, 0);
    }
    let p = mixed(u64::MAX - 1, &[0x0513], &[(0, X, &[0xa0, 2, 2, 0x90])]);
    assert_eq!(check(&p, &[], Trap(3, 2)).x[10], 42);
    let p = mixed((1 << 38) - 2, &[0x0513], &[]);
    check(&p, &[], Trap(12, 1 << 38));
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn compressed_store_consumes_reservation() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    for (h, result) in [
        (0xe00c, 1),
        (0x6008, 0),
        (0xa000, 1),
        (0x2000, 0),
        (0x0001, 0),
    ] {
        // LR.D, compressed store/load/NOP, SC.D, ECALL
        let code = [0x302f, 0x1004, h, 0x352f, 0x18b4, 0x0073, 0];
        let p = mixed(ENTRY, &code, &[(HIGH_HALF, R | W, &[])]);
        check(
            &p,
            &[(8, HIGH_HALF), (11, 42), (17, RESULT_CALL.into())],
            Done(result),
        );
    }
    let p = mixed(
        ENTRY + 4090,
        &[0x302f, 0x1004, 0x0513],
        &[(HIGH_HALF, R | W, &[])],
    );
    let r = check(&p, &[(8, HIGH_HALF)], Trap(12, ENTRY + 4096));
    assert_eq!(r.reservation, None);
}

#[test]
#[ignore = "requires an active WHP hypervisor"]
fn block_limit_counts_instructions() {
    let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
    let p = mixed(ENTRY, &[0x0505; BLOCK_WORDS + 1], &[]);
    for backend in Backend::ALL {
        let mut m = Machine::new(&p, backend).unwrap();
        m.ctx().exec.left = 1;
        assert_eq!(m.execute(BLOCK_WORDS).unwrap(), Stop::Budget);
        let c = m.ctx();
        assert_eq!((c.exec.key, c.x[10]), (ENTRY + 128, 64));
    }
}
