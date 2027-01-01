#![no_std]
#![no_main]

core::arch::global_asm!(include_str!("rv64-sbi.S"), options(raw));

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { core::arch::asm!("ebreak", options(noreturn)) }
}
