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
    .quad dispatch, page_fault, trap, soft_refill, page_fault_full, clear_shadow
trap:
    // External images have no trap vector. Preserve all integer registers.
    mov eax, [r15 + {pc}]
    mov [r15 + {sepc}], eax
    mov eax, [r15 + {stvec}]
    test eax, eax
    jz terminal_trap
    mov [r15 + {pc}], eax
dispatch:
    // R15 points to Cpu and R14 to this dispatcher for every JIT block.
    cmp dword ptr [r15 + {left}], 0
    je exhausted
    mov eax, [r15 + {pc}]
    test al, 3
    jnz miss
    mov ecx, eax
    and ecx, {mask}
    mov rdx, {table}
    // (PC / 4 % slots) * 16. Mappings are immutable for this machine.
    lea rdx, [rdx + rcx*4]
    cmp [rdx], eax
    jne miss
    mov rdx, [rdx + 8]
    test rdx, rdx
    jz miss
    dec dword ptr [r15 + {left}]
    jmp rdx
miss:
    out {translate}, al
    ud2
exhausted:
    out {budget}, al
    ud2
terminal_trap:
    out {terminal}, al
    ud2

    // Pick a specialized handler in the IDT at setup. Neither refill path
    // needs a run-time mode check for tracking.
    .macro handle_page_fault target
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
    call \target
    add rsp, 40
    test eax, eax
    jz 2f
    mov [rsp + 64], r13  // replace saved RIP with trap, past 7 GPRs and error code
2:
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rax
    add rsp, 8  // discard #PF error code
    iretq
    .endm
page_fault:
    handle_page_fault refill
page_fault_full:
    handle_page_fault refill_full
"#,
    pc = const PC,
    sepc = const core::mem::offset_of!(Cpu, sepc),
    stvec = const core::mem::offset_of!(Cpu, stvec),
    mask = const (DISPATCH_SLOTS - 1) * 4,
    table = const HIGH + DISPATCH_TABLE,
    left = const LEFT,
    translate = const TRANSLATE,
    budget = const BUDGET,
    terminal = const TRAP,
);

fn stop<const PORT: u8>() -> ! {
    // SAFETY: a WHP I/O exit is terminal for this invocation.
    unsafe { asm!("out {port}, al", "ud2", port = const PORT, options(noreturn)) }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    stop::<BUG>()
}

fn resolve(va: u32, access: Access, shadow: bool) -> Option<(sv32::Mapping, u32)> {
    // SAFETY: the high direct map covers disjoint, aligned state and RAM.
    // One VP runs and the host does not access these bytes until an exit.
    let cpu = unsafe { &mut *((HIGH + STATE) as *mut Cpu) };
    let ram = unsafe { core::slice::from_raw_parts_mut((HIGH + RAM) as *mut u32, RAM_SIZE / 4) };
    if shadow != (cpu.tlb_mask == 0) {
        stop::<BUG>();
    }
    cpu.faults += shadow as u32;
    match walk(ram, cpu.satp, va, access) {
        Ok(mapping) => {
            cpu.refills += 1;
            Some((mapping, cpu.tlb_mask))
        }
        Err(cause) => {
            cpu.scause = cause;
            cpu.stval = va;
            None
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn refill(address: u64, error: u64) -> u32 {
    shadow_refill::<true>(address, error)
}

#[unsafe(no_mangle)]
extern "C" fn refill_full(address: u64, error: u64) -> u32 {
    shadow_refill::<false>(address, error)
}

fn shadow_refill<const TRACK: bool>(address: u64, error: u64) -> u32 {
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
    let Some((mapping, _)) = resolve(va, access, true) else {
        return 1;
    };
    let target = RAM + (mapping.pa & !(PAGE - 1));
    let pte = (1u64 << 63) | target as u64 | if mapping.writable { 3 } else { 1 };
    let slot = HIGH + SHADOW + (va as usize / PAGE) * 8;
    if TRACK {
        // SAFETY: the tracker has its own aligned direct-map storage.
        // The single VP never runs a clear during a refill.
        unsafe { (*((HIGH + TRACKER) as *mut ShadowTracker)).mark(va) };
    }
    // SAFETY: the shadow array has one slot for every possible VPN.
    unsafe {
        (slot as *mut u64).write_volatile(pte);
        asm!("invlpg [{}]", in(reg) address, options(nostack, preserves_flags));
    }
    0
}

// The JIT performs the CR3 reload after this call for every real fence.
#[unsafe(no_mangle)]
extern "C" fn clear_shadow() {
    // SAFETY: only this VP accesses the tracker. The high direct map is
    // independent of the low mappings being invalidated.
    let tracker = unsafe { &mut *((HIGH + TRACKER) as *mut ShadowTracker) };
    tracker.drain(|table| {
        // SAFETY: each bit represents exactly one reserved 4 KiB table.
        // The runtime and the generated code always keep DF clear.
        unsafe {
            asm!(
                "rep stosq",
                inout("rdi") HIGH + SHADOW + table * PAGE => _,
                inout("rcx") PAGE / 8 => _,
                in("rax") 0u64,
                options(nostack, preserves_flags),
            );
        }
    });
}

// The generated caller expects the translated address, or zero on a trap.
#[unsafe(no_mangle)]
extern "C" fn soft_refill(va: u32, store: u32) -> u64 {
    let access = if store == 0 {
        Access::Load
    } else {
        Access::Store
    };
    let Some((mapping, mask)) = resolve(va, access, false) else {
        return 0;
    };
    let index = ((va >> 12) & mask) as usize;
    if index >= Backend::Tlb1024.entries() {
        stop::<BUG>();
    }
    let entry = Entry::new(va, mapping.pa, mapping.writable);
    // SAFETY: the aligned table is reserved in the high map. Only this VP
    // touches it and the generated code resumes after this write completes.
    unsafe { ((HIGH + TLB) as *mut Entry).add(index).write(entry) };
    (HIGH + RAM + mapping.pa) as u64
}
