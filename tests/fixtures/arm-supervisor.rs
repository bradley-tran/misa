#![no_std]
#![no_main]

core::arch::global_asm!(include_str!("arm-supervisor.S"), options(raw));

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { core::arch::asm!("bkpt #0", options(noreturn)) }
}
