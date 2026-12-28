//! ARMv5TE signed arithmetic. Only the sticky Q byte can change here.
use super::*;
use crate::execution::Scratch;

// Immediately follow the signed ADD or SUB. On overflow, the wrapped
// result's sign is the opposite of the required saturation endpoint.
fn overflow(code: &mut Code, saturate: bool) {
    let ok = code.jcc(1); // JNO
    code.emit(&[0x41, 0xc6, 0x47, Q, 1]);
    if saturate {
        code.emit(&[0xc1, 0xf8, 31, 0x35]); // sar eax,31; xor eax,INT_MIN
        code.imm(0x8000_0000);
    }
    code.patch(ok);
}

fn half(code: &mut Code, dst: Scratch, top: bool) {
    match (dst, top) {
        (Ax, false) => code.emit(&[0x0f, 0xbf, 0xc0]), // movsx eax,ax
        (Cx, false) => code.emit(&[0x0f, 0xbf, 0xc9]),
        (Ax, true) => code.emit(&[0xc1, 0xf8, 16]), // sar eax,16
        (Cx, true) => code.emit(&[0xc1, 0xf9, 16]),
    }
}

// The caller matched bits 27:20 = 00010xx0 and handled BX/BLX.
pub(super) fn emit(code: &mut Code, plan: &Plan, w: u32) -> bool {
    let op = w >> 21 & 3;
    let hi = (w >> 16 & 15) as usize;
    let lo = (w >> 12 & 15) as usize;
    let rs = (w >> 8 & 15) as usize;
    let rm = (w & 15) as usize;
    if [hi, lo, rs, rm].contains(&15) {
        return false;
    }

    if w & 0xff0 == 0x050 {
        // Q[D]ADD / Q[D]SUB. Double and clamp Rn before combining with Rm.
        if op >= 2 {
            plan.read(code, Ax, reg(hi));
            code.emit(&[0x01, 0xc0]); // add eax,eax
            overflow(code, true);
            code.emit(&[0x89, 0xc1]); // mov ecx,eax
        } else {
            plan.read(code, Cx, reg(hi));
        }
        plan.read(code, Ax, reg(rm));
        code.emit(&[if op & 1 == 0 { 0x01 } else { 0x29 }, 0xc8]);
        overflow(code, true);
        plan.write(code, reg(lo), Ax);
        return true;
    }

    let x = w & 32 != 0;
    let y = w & 64 != 0;
    let multiply_only = op == 3 || (op == 1 && x);
    if w & 0x90 != 0x80 || (multiply_only && lo != 0) || (op == 2 && hi == lo) {
        return false;
    }
    plan.read(code, Ax, reg(rm));
    plan.read(code, Cx, reg(rs));
    half(code, Cx, y);
    if op == 1 {
        // SMULWy / SMLAWy take bits 47:16 of the signed 48-bit product.
        code.emit(&[0x48, 0x98, 0x48, 0x63, 0xc9]); // cdqe; movsxd rcx,ecx
        code.emit(&[0x48, 0x0f, 0xaf, 0xc1, 0x48, 0xc1, 0xf8, 16]);
    } else {
        half(code, Ax, x);
        code.emit(&[0x0f, 0xaf, 0xc1]); // imul eax,ecx
    }
    if op == 2 {
        // SMLALxy. Add the zero-extended low word to the signed product.
        // Its upper word now includes both the sign extension and carry.
        code.emit(&[0x48, 0x98]);
        plan.read(code, Cx, reg(lo));
        code.emit(&[0x48, 0x01, 0xc8]);
        plan.write(code, reg(lo), Ax);
        code.emit(&[0x48, 0xc1, 0xe8, 32]); // shr rax,32
        plan.read(code, Cx, reg(hi));
        code.emit(&[0x01, 0xc8]);
    } else if !multiply_only {
        plan.read(code, Cx, reg(lo));
        code.emit(&[0x01, 0xc8]); // SMLAxy / SMLAWy wrap on overflow
        overflow(code, false);
    }
    plan.write(code, reg(hi), Ax);
    true
}
