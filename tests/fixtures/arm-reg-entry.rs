// Only the startup and result protocol are handwritten. The linker puts
// the Rust workload on a separate page from this entry stub.
use core::arch::{asm, global_asm};

global_asm!(
    r#"
    .arm
    .section .text.entry,"ax"
    .globl _start
    .type _start,%function
_start:
    bl workload
    ldr r7, =0x4d495341
    svc #0
    .ltorg
    "#
);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { asm!("bkpt #0", options(noreturn)) }
}
