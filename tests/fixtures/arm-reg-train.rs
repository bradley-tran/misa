#![no_std]
#![no_main]

include!("arm-reg-entry.rs");

// Train on the sum, sum of squares, extrema and count above a threshold.
static INPUT: [u32; 1024] = {
    let mut data = [0; 1024];
    let mut i = 0;
    while i < data.len() {
        data[i] = ((i * 73 + i * i * 17) % 1009) as u32;
        i += 1;
    }
    data
};

#[unsafe(no_mangle)]
pub extern "C" fn workload() -> u32 {
    let (mut sum, mut squares, mut high) = (0u32, 0u32, 0u32);
    let (mut min, mut max) = (u32::MAX, 0u32);
    for i in 0..32768 {
        let x = unsafe { core::ptr::read_volatile(&INPUT[i & 1023]) };
        sum = sum.wrapping_add(x);
        squares = squares.wrapping_add(x * x);
        min = min.min(x);
        max = max.max(x);
        high += u32::from(x > 500);
    }
    sum ^ squares ^ min ^ max ^ high
}
