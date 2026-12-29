#![no_std]
#![no_main]

include!("arm-reg-entry.rs");

// Four integer low-pass filters with different response times.
#[unsafe(no_mangle)]
pub extern "C" fn workload() -> u32 {
    let (mut a, mut b, mut c, mut d) = (0, 0, 0, 0);
    let mut signal = 12345u32;
    for _ in 0..32768 {
        signal = signal.wrapping_mul(1664525).wrapping_add(1013904223);
        let x = (signal >> 16) as i32;
        a += (x - a) >> 2;
        b += (x - b) >> 3;
        c += (x - c) >> 4;
        d += (x - d) >> 5;
    }
    (a + 3 * b + 5 * c + 7 * d) as u32
}
