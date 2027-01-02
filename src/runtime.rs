//! Built separately by build.rs. Only this image and the translated blocks
//! execute in the partition. No Windows imports or host addresses.
#![no_std]
#![no_main]

mod abi;
#[path = "runtime/arm.rs"]
mod arm;
#[allow(dead_code)]
mod arm_system;
mod guest;
#[path = "runtime/rv64.rs"]
mod rv64;
#[allow(dead_code)]
mod sv32;
#[allow(dead_code)]
mod sv39;

use abi::*;
use core::arch::{asm, global_asm};
use guest::Effect;
use sv32::Access;

global_asm!(
    r#"
    .text
    .globl vectors
vectors:
    .quad dispatch, page_fault, trap, soft_refill, page_fault_full, clear_shadow, instruction, sbi_dispatch, reuse_dispatch
    .quad legacy_dispatch, native_dispatch, legacy_fault, native_fault, flat_refill, exit_trap
    .quad mapped_fault, mapped_refill
    .quad arm_dispatch, arm_fault, arm_refill, arm_trap, arm_instruction
    .quad arm_linux_dispatch, arm_reuse_dispatch, arm_disk_dispatch
    .quad rv64_fault, rv64_refill, rv64_instruction
    .quad rv64_dispatch, rv64_trap, rv64_system
    .quad rv64_sbi_dispatch, rv64_reuse_dispatch
trap:
    // Reached from the JIT, a redirected #PF, or a host fetch failure.
    // A data miss can instead request host MMIO. In both cases unwind
    // the fault frame / refill call before leaving the partition.
    cmp dword ptr [r15 + {event}], {mmio}
    je event_exit
    sub rsp, 32
    call deliver_trap
    add rsp, 32
    jmp r14

    .macro lookup tick, slow, key={pc}, budget={left}, wide=0
    // R15 points to the context and R14 to this dispatcher for every block.
    .if \wide
    mov rax, [r15 + \key]
    .else
    mov eax, [r15 + \key]
    test al, 3
    jnz miss
    .endif
    mov ecx, eax
    and ecx, {mask}
    mov rdx, {table}
    // (PC / 4 % slots) * 16. Entries are scoped to the current context.
    lea rdx, [rdx + rcx*4]
    .if \wide
    cmp [rdx], rax
    .else
    cmp [rdx], eax
    .endif
    jne \slow
    mov rdx, [rdx + 8]
    test rdx, rdx
    jz \slow
    dec dword ptr [r15 + \budget]
    .if \tick
    inc qword ptr [r15 + \tick]
    .endif
    jmp rdx
    .endm
dispatch:
    cmp dword ptr [r15 + {left}], 0
    je exhausted
    lookup 0, miss
    .macro sbi_poll
    // Resumable exits must happen here, after all helper frames have unwound.
    cmp dword ptr [r15 + {event}], 0
    jne event_exit
    cmp dword ptr [r15 + {left}], 0
    je exhausted
    cmp dword ptr [r15 + {external}], 0
    jne 2f
    mov rax, [r15 + {time}]
    cmp rax, [r15 + {deadline}]
    jb 1f
2:
    sub rsp, 32
    call poll_interrupts
    add rsp, 32
1:
    .endm
sbi_dispatch:
    sbi_poll
    lookup {time}, miss
reuse_dispatch:
    sbi_poll
retry_lookup:
    lookup {time}, probe
probe:
    sub rsp, 32
    call reuse_block
    add rsp, 32
    test eax, eax
    // Rejoin after interrupt polling. Only a successful lookup charges
    // one block and advances virtual time.
    jnz retry_lookup
    jmp miss
event_exit:
    mov edx, [r15 + {event}]
    mov dword ptr [r15 + {event}], 0
    out dx, al
    ud2
miss:
    out {translate}, al
    ud2
exhausted:
    out {budget}, al
    ud2

    // Flat-memory experiments share the RV32 lookup sequence. The control
    // uses the old register contract and word PC. Native keys include mode
    // bits. Only RAX, RCX and RDX may be clobbered between cached blocks.
legacy_dispatch:
    cmp dword ptr [r15 + {exec_left}], 0
    je exhausted
    lookup 0, miss, {exec_key}, {exec_left}
native_dispatch:
    cmp dword ptr [r15 + {exec_left}], 0
    je exit_budget
    lookup 0, exit_miss, {exec_key}, {exec_left}, 1
arm_dispatch:
    cmp dword ptr [r15 + {exec_left}], 0
    je exit_budget
    lookup 0, arm_miss, {exec_key}, {exec_left}, 1
    .macro arm_poll
    cmp dword ptr [r15 + {arm_event}], 0
    jne arm_event
    cmp dword ptr [r15 + {arm_used}], {arm_limit}
    jae arm_event
    cmp dword ptr [r15 + {exec_left}], 0
    je exit_budget
    test byte ptr [r15 + {arm_control}], 128
    jnz 1f
    mov rax, [r15 + {arm_ticks}]
    cmp rax, [r15 + {arm_deadline}]
    jb 1f
    // The trap stub saves every live pin before switching banks.
    mov dword ptr [r15 + {exec_kind}], {board_irq}
    jmp [r15 + {exec_trap}]
1:
    .endm
arm_event:
    mov edx, {arm_event_port}
    jmp [r15 + {leave}]

    .macro dispatch_helper helper
    // Keep the volatile pins live until the normal leave or synchronized
    // trap stub saves them. Fetch and timer polling don't modify GPRs.
    push r9
    push r10
    push r11
    sub rsp, 40
    call \helper
    add rsp, 40
    pop r11
    pop r10
    pop r9
    .endm
    .macro rv64_poll_events
    // A completed ECALL must reach the host even on the last allowed block.
    mov edx, [r15 + {rv64_event}]
    test edx, edx
    je 1f
    mov dword ptr [r15 + {rv64_event}], 0
    jmp [r15 + {leave}]
1:
    cmp dword ptr [r15 + {exec_left}], 0
    je exit_budget
    cmp qword ptr [r15 + {rv64_pending}], 0
    jne 3f
    mov rax, [r15 + {rv64_time}]
    cmp rax, [r15 + {rv64_deadline}]
    jb 2f
3:
    dispatch_helper rv64_poll
2:
    .endm
rv64_reuse_dispatch:
    rv64_poll_events
    lookup {rv64_time}, rv64_probe, {exec_key}, {exec_left}, 1
rv64_probe:
    dispatch_helper rv64_reuse_fetch
    // Rejoin after polling. Only the successful L1 lookup charges a hit.
    cmp eax, 2
    je 2b
    jmp rv64_fetched
rv64_sbi_dispatch:
    rv64_poll_events
    lookup {rv64_time}, rv64_miss, {exec_key}, {exec_left}, 1
rv64_dispatch:
    cmp dword ptr [r15 + {exec_left}], 0
    je exit_budget
    lookup 0, rv64_miss, {exec_key}, {exec_left}, 1
rv64_miss:
    dispatch_helper rv64_fetch
rv64_fetched:
    test eax, eax
    jnz exit_miss
    jmp [r15 + {exec_trap}]
    .macro arm_cached helper
    arm_poll
2:
    lookup {arm_ticks}, 3f, {exec_key}, {exec_left}, 1
3:
    dispatch_helper \helper
    // Rejoin after IRQ polling. Only lookup charges a tick for a hit.
    cmp eax, 2
    je 2b
    jmp arm_fetched
    .endm
arm_reuse_dispatch:
    arm_cached arm_reuse_fetch
arm_disk_dispatch:
    arm_cached arm_disk_fetch
arm_linux_dispatch:
    arm_poll
    lookup {arm_ticks}, arm_miss, {exec_key}, {exec_left}, 1
arm_miss:
    dispatch_helper arm_fetch
arm_fetched:
    test eax, eax
    jnz exit_miss
    jmp [r15 + {exec_trap}]
exit_budget:
    mov edx, {budget}
    jmp [r15 + {leave}]
exit_miss:
    mov edx, {translate}
    jmp [r15 + {leave}]
exit_trap:
    mov edx, {trap_port}
    jmp [r15 + {leave}]

    // Pick a specialized handler in the IDT at setup. Neither refill path
    // needs a run-time mode check for tracking.
    .macro handle_page_fault target, indirect=0, checked=0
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
    .if \checked
    // A checked single access returns the high direct address. Change
    // only saved RCX, retry the same [rcx] operand and leave the PTE absent.
    cmp rax, 1
    jbe 1f
    mov [rsp + 40], rax
    jmp 2f
1:
    .endif
    test eax, eax
    jz 2f
    // Replace saved RIP with trap, past 7 GPRs and error code.
    .if \indirect
    mov rax, [r15 + {exec_trap}]
    mov [rsp + 64], rax
    .else
    mov [rsp + 64], r13
    .endif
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
legacy_fault:
    handle_page_fault flat_fault
native_fault:
    handle_page_fault flat_fault, 1
mapped_fault:
    handle_page_fault protected_fault, 1
arm_fault:
    handle_page_fault arm_shadow, 1, 1
rv64_fault:
    handle_page_fault rv64_shadow, 1, 1
"#,
    exec_key = const core::mem::offset_of!(Execution, key),
    exec_kind = const core::mem::offset_of!(Execution, fault_kind),
    rv64_pending = const core::mem::offset_of!(sv39::Context, sys.pending),
    rv64_event = const core::mem::offset_of!(sv39::Context, event),
    rv64_time = const core::mem::offset_of!(sv39::Context, sys.time),
    rv64_deadline = const core::mem::offset_of!(sv39::Context, sys.deadline),
    arm_ticks = const core::mem::offset_of!(arm_system::Context, board.ticks),
    arm_deadline = const core::mem::offset_of!(arm_system::Context, board.deadline),
    arm_control = const core::mem::offset_of!(arm_system::Context, sys.control),
    arm_used = const core::mem::offset_of!(arm_system::Context, board.used),
    arm_event = const core::mem::offset_of!(arm_system::Context, board.event),
    arm_limit = const arm_system::board::BUFFER_LIMIT,
    board_irq = const arm_system::BOARD_IRQ,
    arm_event_port = const ARM_EVENT,
    exec_left = const core::mem::offset_of!(Execution, left),
    exec_trap = const core::mem::offset_of!(Execution, trap),
    leave = const core::mem::offset_of!(Execution, leave),
    trap_port = const TRAP,
    pc = const PC,
    mask = const (DISPATCH_SLOTS - 1) * 4,
    table = const HIGH + DISPATCH_TABLE,
    left = const LEFT,
    event = const core::mem::offset_of!(Cpu, host_event),
    mmio = const MMIO,
    external = const core::mem::offset_of!(Cpu, external_pending),
    time = const core::mem::offset_of!(Cpu, time),
    deadline = const core::mem::offset_of!(Cpu, deadline),
    translate = const TRANSLATE,
    budget = const BUDGET,
);

fn stop<const PORT: u8>() -> ! {
    // SAFETY: a WHP I/O exit is terminal for this invocation.
    unsafe { asm!("out {port}, al", "ud2", port = const PORT, options(noreturn)) }
}

// Fixed, identity-mapped data RAM for translation experiments. No guest
// page tables, devices or guest-specific exception delivery are involved.
fn flat_access<const MAPPED: bool>(va: u32, store: bool, shadow: bool) -> Option<(u32, bool)> {
    // SAFETY: the flat-memory VP has sole access to its execution prefix.
    let ctx = unsafe { &mut *((HIGH + STATE) as *mut Execution) };
    if shadow != (ctx.tlb_mask == 0) {
        stop::<BUG>();
    }
    ctx.faults += u32::from(shadow);
    let perms = if va as usize >= RAM_SIZE {
        0
    } else if MAPPED {
        // SAFETY: one byte for each page in RAM, installed before entry.
        unsafe { *((HIGH + FLAT_PERMS + va as usize / PAGE) as *const u8) }
    } else {
        FLAT_R | FLAT_W
    };
    if perms & (if store { FLAT_W } else { FLAT_R }) == 0 {
        ctx.fault_va = va;
        ctx.fault_kind = if store { WRITE_FAULT } else { READ_FAULT };
        return None;
    }
    ctx.refills += 1;
    Some((ctx.tlb_mask, perms & FLAT_W != 0))
}

#[unsafe(no_mangle)]
extern "C" fn flat_fault(address: u64, error: u64) -> u32 {
    flat_shadow::<false>(address, error)
}

#[unsafe(no_mangle)]
extern "C" fn protected_fault(address: u64, error: u64) -> u32 {
    flat_shadow::<true>(address, error)
}

fn flat_shadow<const MAPPED: bool>(address: u64, error: u64) -> u32 {
    // A store after a successful read of an immutable page has P=1, W=1.
    if address > u32::MAX as u64 || !(matches!(error, 0 | 2) || (MAPPED && error == 3)) {
        stop::<BUG>();
    }
    let Some((_, writable)) = flat_access::<MAPPED>(address as u32, error & 2 != 0, true) else {
        return 1;
    };
    let page = address as usize / PAGE;
    let pte = (1u64 << 63) | (RAM + page * PAGE) as u64 | if writable { 3 } else { 1 };
    // SAFETY: the address is in flat RAM and each VP owns its shadow table.
    unsafe {
        ((HIGH + SHADOW) as *mut u64).add(page).write_volatile(pte);
        asm!("invlpg [{}]", in(reg) address, options(nostack, preserves_flags));
    }
    0
}

#[unsafe(no_mangle)]
extern "C" fn flat_refill(va: u32, store: u32) -> u64 {
    flat_soft::<false>(va, store)
}

#[unsafe(no_mangle)]
extern "C" fn mapped_refill(va: u32, store: u32) -> u64 {
    flat_soft::<true>(va, store)
}

fn flat_soft<const MAPPED: bool>(va: u32, store: u32) -> u64 {
    let Some((mask, writable)) = flat_access::<MAPPED>(va, store != 0, false) else {
        return 0;
    };
    let index = ((va >> 12) & mask) as usize;
    if index >= Backend::Tlb1024.entries() {
        stop::<BUG>();
    }
    // SAFETY: a bounded index within the VP's private software TLB.
    unsafe {
        ((HIGH + TLB) as *mut Entry)
            .add(index)
            .write(Entry::new(va, va as usize, writable))
    };
    (HIGH + RAM + va as usize) as u64
}

#[unsafe(no_mangle)]
extern "C" fn reuse_block() -> u32 {
    // SAFETY: only the reuse dispatcher calls this helper. The host appends
    // a page-aligned, read-only index and snapshots after guest RAM. State,
    // RAM, cache, and L1 are disjoint and the single VP has exclusive access.
    let cpu = unsafe { &mut *((HIGH + STATE) as *mut Cpu) };
    let pc = cpu.pc;
    let index = HIGH + RAM + cpu.ram_bytes();
    cpu.reuse.probes += 1;
    // SAFETY: slot() always yields a 16-bit index into 65,536 entries.
    let block = unsafe { *(index as *const CachedBlock).add(CachedBlock::slot(pc)) };
    if !block.matches(pc) {
        return 0;
    }
    // SAFETY: the host maps precisely this much RAM before the index.
    let ram =
        unsafe { core::slice::from_raw_parts_mut((HIGH + RAM) as *mut u32, cpu.ram_bytes() / 4) };
    let Ok(fetch) = sv32::walk(ram, cpu, pc, Access::Fetch) else {
        // The original host fetch-fault path owns trap delivery and budget.
        cpu.reuse.denied += 1;
        return 0;
    };
    cpu.sv32_fetch |= u32::from(fetch.pa != pc as usize);
    // Translation depends only on the virtual PC and words within this
    // machine's fixed backend/profile. A new physical page is fine if equal.
    let saved = (index + L2_INDEX + block.source as usize) as *const u32;
    let start = fetch.pa / 4;
    let Some(words) = ram.get(start..start + block.bytes as usize / 4) else {
        stop::<BUG>();
    };
    for (i, &word) in words.iter().enumerate() {
        // SAFETY: matches() bounds the aligned snapshot and its guest page.
        if word != unsafe { *saved.add(i) } {
            cpu.reuse.changed += 1;
            return 0;
        }
    }
    let target = index + L2_INDEX + L2_SOURCE + block.code as usize;
    let slot = HIGH + dispatch_slot(pc.into());
    // SAFETY: the L1 mapping contains DISPATCH_SLOTS aligned pairs of qwords.
    unsafe { (slot as *mut [u64; 2]).write([pc as u64, target as u64]) };
    cpu.reuse.hits += 1;
    1
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    stop::<BUG>()
}

fn invalidate(cpu: &mut Cpu, effect: Effect) {
    match effect {
        Effect::TerminalTrap => stop::<TRAP>(),
        Effect::Result => stop::<RESULT>(),
        _ => {}
    }
    invalidate_mappings(
        matches!(effect, Effect::All | Effect::Code),
        matches!(effect, Effect::All | Effect::Data),
        cpu.tlb_mask,
        cpu.full_shadow != 0,
    );
    if matches!(effect, Effect::All | Effect::Data) {
        cpu.invalidations += 1;
    }
}

fn invalidate_mappings(code: bool, data: bool, tlb_mask: u32, full_shadow: bool) {
    // Every direct entry point is in L1. L2 candidates always require a
    // fresh instruction fetch and exact word comparison, even after FENCE.I.
    if code {
        // SAFETY: dispatch slots reside in their own writable high mapping.
        unsafe { clear(HIGH + DISPATCH_TABLE, DISPATCH_SLOTS * SLOT_SIZE) };
    }
    if data {
        if tlb_mask == 0 {
            if full_shadow {
                // SAFETY: the full-clear backend owns the entire shadow array.
                unsafe { clear(HIGH + SHADOW, SHADOW_SIZE) };
            } else {
                clear_shadow();
            }
            // SAFETY: reload the active page root, flushing stale low mappings.
            unsafe {
                asm!("mov rax, cr3", "mov cr3, rax", out("rax") _, options(nostack, preserves_flags))
            };
        } else {
            // SAFETY: tlb_mask is set from the backend's table size by the host.
            unsafe { clear(HIGH + TLB, (tlb_mask as usize + 1) * size_of::<Entry>()) };
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn deliver_trap() {
    // SAFETY: the VP has sole access to the aligned CPU state.
    let cpu = unsafe { &mut *((HIGH + STATE) as *mut Cpu) };
    let effect = guest::trap(cpu);
    invalidate(cpu, effect);
}

#[unsafe(no_mangle)]
extern "C" fn poll_interrupts() {
    // SAFETY: the VP has sole access to the aligned CPU state.
    let cpu = unsafe { &mut *((HIGH + STATE) as *mut Cpu) };
    let effect = guest::interrupt(cpu);
    invalidate(cpu, effect);
}

#[unsafe(no_mangle)]
extern "C" fn instruction(word: u32) {
    // SAFETY: high mappings of CPU and guest RAM are disjoint and only
    // this VP can access them until it returns to the host.
    let cpu = unsafe { &mut *((HIGH + STATE) as *mut Cpu) };
    let ram =
        unsafe { core::slice::from_raw_parts_mut((HIGH + RAM) as *mut u32, cpu.ram_bytes() / 4) };
    let effect = guest::execute(cpu, ram, word).unwrap_or_else(|(cause, value)| {
        cpu.scause = cause;
        cpu.stval = value;
        guest::trap(cpu)
    });
    invalidate(cpu, effect);
}

fn resolve(va: u32, access: Access, shadow: bool, word: u32) -> Option<(sv32::Mapping, u32)> {
    // SAFETY: the high direct map covers disjoint, aligned state and RAM.
    // One VP runs and the host does not access these bytes until an exit.
    let cpu = unsafe { &mut *((HIGH + STATE) as *mut Cpu) };
    let ram =
        unsafe { core::slice::from_raw_parts_mut((HIGH + RAM) as *mut u32, cpu.ram_bytes() / 4) };
    if shadow != (cpu.tlb_mask == 0) {
        stop::<BUG>();
    }
    cpu.faults += shadow as u32;
    let word_io = word >> 12 & 7 == 2;
    match sv32::translate(ram, cpu, va, access, word_io) {
        Ok(mapping) if mapping.pa >= cpu.ram_bytes() => {
            cpu.mmio_pa = mapping.pa as u32;
            cpu.mmio_word = word;
            cpu.host_event = MMIO.into();
            None
        }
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
extern "C" fn refill(address: u64, error: u64, word: u32) -> u32 {
    shadow_refill::<true>(address, error, word)
}

#[unsafe(no_mangle)]
extern "C" fn refill_full(address: u64, error: u64, word: u32) -> u32 {
    shadow_refill::<false>(address, error, word)
}

fn shadow_refill<const TRACK: bool>(address: u64, error: u64, word: u32) -> u32 {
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
    let Some((mapping, _)) = resolve(va, access, true, word) else {
        return 1;
    };
    install_shadow(va, mapping.pa, mapping.writable, TRACK);
    0
}

fn install_shadow(va: u32, pa: usize, writable: bool, track: bool) {
    let target = RAM + (pa & !(PAGE - 1));
    let pte = (1u64 << 63) | target as u64 | if writable { 3 } else { 1 };
    let slot = HIGH + SHADOW + (va as usize / PAGE) * 8;
    if track {
        // SAFETY: the tracker has its own aligned direct-map storage.
        // The single VP never runs a clear during a refill.
        unsafe { (*((HIGH + TRACKER) as *mut ShadowTracker)).mark(va) };
    }
    // SAFETY: the shadow array has one slot for every possible VPN.
    unsafe {
        (slot as *mut u64).write_volatile(pte);
        asm!("invlpg [{}]", in(reg) va as u64, options(nostack, preserves_flags));
    }
}

// SAFETY: caller supplies a writable range of whole qwords, inaccessible
// to other VPs. The runtime and generated code always keep DF clear.
unsafe fn clear(address: usize, bytes: usize) {
    unsafe {
        asm!("rep stosq", inout("rdi") address => _, inout("rcx") bytes / 8 => _,
            in("rax") 0u64, options(nostack, preserves_flags));
    }
}

// The caller performs the CR3 reload after this call for every real fence.
#[unsafe(no_mangle)]
extern "C" fn clear_shadow() {
    // SAFETY: only this VP accesses the tracker. The high direct map is
    // independent of the low mappings being invalidated.
    let tracker = unsafe { &mut *((HIGH + TRACKER) as *mut ShadowTracker) };
    tracker.drain(|table| {
        // SAFETY: each bit represents exactly one reserved 4 KiB table.
        unsafe { clear(HIGH + SHADOW + table * PAGE, PAGE) };
    });
}

// Return zero to unwind to the shared trap / MMIO entry on a non-RAM access.
#[unsafe(no_mangle)]
extern "C" fn soft_refill(va: u32, store: u32, word: u32) -> u64 {
    let access = if store == 0 {
        Access::Load
    } else {
        Access::Store
    };
    let Some((mapping, mask)) = resolve(va, access, false, word) else {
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
