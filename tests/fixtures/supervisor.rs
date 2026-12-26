#![no_std]
#![no_main]

// Use rustc's assembler and bundled linker, like the checksum fixture.
core::arch::global_asm!(include_str!("supervisor.S"), options(raw));

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { core::arch::asm!("ebreak", options(noreturn)) }
}
