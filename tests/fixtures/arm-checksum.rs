#![no_std]
#![no_main]

use core::arch::{asm, global_asm};

#[unsafe(no_mangle)]
static mut INPUT: [u8; 256] = {
    let mut data = [0; 256];
    let mut i = 0;
    while i < data.len() {
        data[i] = i as u8;
        i += 1;
    }
    data
};

#[unsafe(no_mangle)]
static mut SUM: u32 = 0;

// Keep the stack aligned at the call. Both the entry and the callee run
// in ARM state. SUM is in BSS, so the initial accumulator must be zero.
global_asm!(
    r#"
    .arm
    .section .text.entry,"ax"
    .globl _start
    .type _start,%function
_start:
    ldr r1, =SUM
    ldr r0, [r1]
    sub sp, sp, #8
    str r0, [sp, #4]
    ldr r0, [sp, #4]
    bl checksum
    add sp, sp, #8
    ldr r1, =SUM
    str r0, [r1]
    ldr r0, [r1]
    ldr r7, =0x4d495341
    svc #0
    .ltorg
    "#
);

#[unsafe(no_mangle)]
#[unsafe(link_section = ".text.checksum")]
pub extern "C" fn checksum(mut value: u32) -> u32 {
    for i in 0..256 {
        let byte = unsafe { core::ptr::read_volatile(&raw const INPUT[i]) };
        value = value.rotate_left(5).wrapping_add(byte as u32);
    }
    value
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { asm!("bkpt #0", options(noreturn)) }
}
