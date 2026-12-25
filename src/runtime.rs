//! Built separately by build.rs. Only this image and the translated blocks
//! execute in the partition. No Windows imports or host addresses.
#![no_std]
#![no_main]

mod abi;
#[allow(dead_code)]
mod sv32;

use abi::*;
use core::arch::{asm, global_asm};
use sv32::{Access, walk};

global_asm!(
    r#"
    .text
    .globl vectors
vectors:
    .quad dispatch, page_fault, trap
trap:
    // Deliver the synchronous exception to the RV32 direct-mode vector.
    mov eax, [r15 + {pc}]
    mov [r15 + {sepc}], eax
    mov eax, [r15 + {stvec}]
    mov [r15 + {pc}], eax
dispatch:
    // R15 points to Cpu and R14 to this dispatcher for every JIT block.
    mov eax, [r15 + {pc}]
    sub eax, {base}
    cmp eax, {page}
    jae miss
    test al, 3
    jnz miss
    mov rdx, {table}
    mov rdx, [rdx + rax*2]  // (byte offset / 4) * sizeof(pointer)
    test rdx, rdx
    jz miss
    cmp dword ptr [r15 + {left}], 0
    je exhausted
    dec dword ptr [r15 + {left}]
    jmp rdx
miss:
    out {translate}, al
    ud2
exhausted:
    out {budget}, al
    ud2

page_fault:
    // The x64 exception frame including the error code is 48 bytes.
    // Preserve the volatile GPRs of the Win64 ABI. JIT code uses no SIMD.
    push rax
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    mov rcx, cr2
    mov rdx, [rsp + 56]
    sub rsp, 40  // call shadow space and alignment
    call refill
    add rsp, 40
    test eax, eax
    jz retry
    mov [rsp + 64], r13  // replace saved RIP with trap, past 7 GPRs and error code
retry:
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rax
    add rsp, 8  // discard #PF error code
    iretq
"#,
    pc = const PC,
    sepc = const core::mem::offset_of!(Cpu, sepc),
    stvec = const core::mem::offset_of!(Cpu, stvec),
    base = const CODE_VA,
    page = const PAGE,
    table = const HIGH + DISPATCH_TABLE,
    left = const LEFT,
    translate = const TRANSLATE,
    budget = const BUDGET,
);

fn stop<const PORT: u8>() -> ! {
    // SAFETY: a WHP I/O exit is terminal for this invocation.
    unsafe { asm!("out {port}, al", "ud2", port = const PORT, options(noreturn)) }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    stop::<BUG>()
}

#[unsafe(no_mangle)]
extern "C" fn refill(address: u64, error: u64) -> u32 {
    // Only supervisor data accesses in the low 4 GiB belong to the guest.
    if address > u32::MAX as u64 || error & !3 != 0 || error == 1 {
        stop::<BUG>();
    }
    let va = address as u32;
    let access = if error & 2 == 0 {
        Access::Load
    } else {
        Access::Store
    };

    // SAFETY: the high direct map covers disjoint, aligned state and RAM.
    // One VP runs and the host does not access these bytes until an exit.
    let cpu = unsafe { &mut *((HIGH + STATE) as *mut Cpu) };
    let ram = unsafe { core::slice::from_raw_parts_mut((HIGH + RAM) as *mut u32, RAM_SIZE / 4) };
    cpu.faults += 1;
    match walk(ram, cpu.satp, va, access) {
        Ok(mapping) => {
            let target = RAM + (mapping.pa & !(PAGE - 1));
            let pte = (1u64 << 63) | target as u64 | if mapping.writable { 3 } else { 1 };
            let slot = HIGH + SHADOW + (va as usize / PAGE) * 8;
            // SAFETY: the shadow array has one slot for every possible VPN.
            unsafe {
                (slot as *mut u64).write_volatile(pte);
                asm!("invlpg [{}]", in(reg) address, options(nostack, preserves_flags));
            }
            0
        }
        Err(cause) => {
            cpu.scause = cause;
            cpu.stval = va;
            1
        }
    }
}
