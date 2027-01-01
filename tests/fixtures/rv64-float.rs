#![no_std]
#![no_main]

use core::arch::asm;

static INPUT: [f32; 3] = [1.5, 4.0, 0.5];

#[unsafe(no_mangle)]
#[unsafe(link_section = ".text.entry")]
pub extern "C" fn _start() -> ! {
    // Force actual single-precision operations before widening to double.
    let [a, b, c] = unsafe { core::ptr::read_volatile(&INPUT) };
    let x = f64::from(a * b + c);
    let square = x * x;
    let rounded: u64;
    let flags: u64;
    unsafe {
        asm!(
            "csrw fflags, zero",
            "csrwi frm, 3", // RUP
            "fcvt.l.d {integer}, {value}, dyn",
            "csrr {flags}, fflags",
            "csrw fcsr, zero",
            value = in(freg) square,
            integer = out(reg) rounded,
            flags = out(reg) flags,
            options(nostack),
        );
        if rounded != 43 || flags != 1 {
            asm!("ebreak", options(noreturn));
        }
        asm!("ecall", in("a0") square.to_bits(),
            in("a7") 0x4d49_5341u64, options(noreturn));
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { asm!("ebreak", options(noreturn)) }
}
