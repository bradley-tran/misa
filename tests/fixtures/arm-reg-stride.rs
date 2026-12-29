#![no_std]
#![no_main]

include!("arm-reg-entry.rs");

// One word per page, cycling through twice the software TLB capacity.
static mut PAGES: [u32; 512 * 1024] = [0; 512 * 1024];

#[unsafe(no_mangle)]
pub extern "C" fn workload() -> u32 {
    let mut sum = 0u32;
    for i in 0..32768 {
        // SAFETY: the index stays in bounds and this guest is single-threaded.
        unsafe {
            let slot = &raw mut PAGES[(i & 511) * 1024];
            let old = core::ptr::read_volatile(slot);
            let value = old.rotate_left(3).wrapping_add(i as u32 + 1);
            core::ptr::write_volatile(slot, value);
            sum = sum.wrapping_add(value);
        }
    }
    sum
}
