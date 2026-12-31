#![no_std]
#![no_main]

use core::{
    arch::asm,
    ptr::{read_volatile, write_volatile},
};

static mut INPUT: [u8; 256] = {
    let mut data = [0; 256];
    let mut i = 0;
    while i < data.len() {
        data[i] = i as u8;
        i += 1;
    }
    data
};
static mut SUM: u64 = 0;

#[unsafe(no_mangle)]
#[unsafe(link_section = ".text.entry")]
pub extern "C" fn _start() -> ! {
    // Force a 64-bit stack slot, an out-of-line call, and accesses to .bss.
    unsafe {
        let mut seed = 0;
        write_volatile(&raw mut seed, read_volatile(&raw const SUM));
        let value = checksum(read_volatile(&raw const seed));
        write_volatile(&raw mut SUM, value);
        asm!("ecall", in("a0") read_volatile(&raw const SUM),
            in("a7") 0x4d49_5341u64, options(noreturn));
    }
}

#[inline(never)]
#[unsafe(link_section = ".text.checksum")]
fn checksum(mut value: u64) -> u64 {
    for i in 0..256 {
        let byte = unsafe { read_volatile(&raw const INPUT[i]) };
        value = value.rotate_left(5).wrapping_add(byte as u64);
    }
    value
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { asm!("ebreak", options(noreturn)) }
}
