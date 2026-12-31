#![no_std]
#![no_main]

use core::{
    arch::asm,
    sync::atomic::{AtomicU32, AtomicU64, Ordering::*},
};

static COUNT: AtomicU32 = AtomicU32::new(0x8000_0000);
static VALUE: AtomicU64 = AtomicU64::new(1 << 32);

#[unsafe(no_mangle)]
#[unsafe(link_section = ".text.entry")]
pub extern "C" fn _start() -> ! {
    let old = COUNT.fetch_add(42, AcqRel);
    let next = (1 << 32) | u64::from(COUNT.load(Acquire));
    if old != 0x8000_0000
        || VALUE.compare_exchange(1 << 32, next, AcqRel, Acquire) != Ok(1 << 32)
        || VALUE.compare_exchange(1 << 32, 0, AcqRel, Acquire) != Err(next)
    {
        unsafe { asm!("ebreak", options(noreturn)) }
    }
    unsafe {
        asm!("fence.i", options(nostack));
        asm!("ecall", in("a0") VALUE.load(Acquire),
            in("a7") 0x4d49_5341u64, options(noreturn));
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { asm!("ebreak", options(noreturn)) }
}
