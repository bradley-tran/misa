//! Optional telemetry for a stopped VP. Missing readings stay distinct from zero.
use super::*;
use std::{ffi::c_void, fmt::Write, sync::OnceLock};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};

// Contiguous UINT64s in SDK order within each set. Intercepts consist of
// (count, time) pairs. Older hosts can return a shorter prefix.
pub const NAMES: [&str; 33] = [
    "vp_total_ns",
    "vp_hypervisor_ns",
    "vp_page_faults",
    "vp_exceptions",
    "vp_interrupts",
    "intercept_page_invalidations",
    "intercept_page_invalidations_ns",
    "intercept_control_register",
    "intercept_control_register_ns",
    "intercept_io",
    "intercept_io_ns",
    "intercept_halt",
    "intercept_halt_ns",
    "intercept_cpuid",
    "intercept_cpuid_ns",
    "intercept_msr",
    "intercept_msr_ns",
    "intercept_other",
    "intercept_other_ns",
    "intercept_pending_interrupts",
    "intercept_pending_interrupts_ns",
    "intercept_emulated",
    "intercept_emulated_ns",
    "intercept_debug_register",
    "intercept_debug_register_ns",
    "intercept_page_faults",
    "intercept_page_faults_ns",
    "intercept_nested_page_faults",
    "intercept_nested_page_faults_ns",
    "intercept_hypercalls",
    "intercept_hypercalls_ns",
    "intercept_rdpmc",
    "intercept_rdpmc_ns",
];
const _: () = {
    assert!(size_of::<WHV_PROCESSOR_RUNTIME_COUNTERS>() == 2 * 8);
    assert!(size_of::<WHV_PROCESSOR_EVENT_COUNTERS>() == 3 * 8);
    assert!(size_of::<WHV_PROCESSOR_INTERCEPT_COUNTERS>() == (NAMES.len() - 5) * 8);
};

type Query = unsafe extern "system" fn(
    WHV_PARTITION_HANDLE,
    u32,
    WHV_PROCESSOR_COUNTER_SET,
    *mut c_void,
    u32,
    *mut u32,
) -> i32;

fn query() -> Option<Query> {
    static QUERY: OnceLock<Option<Query>> = OnceLock::new();
    *QUERY.get_or_init(|| {
        // SAFETY: existing WHP imports keep this module loaded throughout the
        // process. Query matches WHvGetVirtualProcessorCounters in the SDK.
        unsafe {
            let module = GetModuleHandleA(c"WinHvPlatform.dll".as_ptr().cast());
            if module.is_null() {
                return None;
            }
            let f = GetProcAddress(module, c"WHvGetVirtualProcessorCounters".as_ptr().cast())?;
            Some(std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                Query,
            >(f))
        }
    })
}

/// Properties for the existing PowerShell host metadata collector.
pub fn capabilities() -> String {
    let api = if query().is_some() { "$true" } else { "$false" };
    let mut details = format!("whp = [ordered]@{{\nvp_counter_api = {api}\n");
    for (key, code, size) in [
        ("present", WHvCapabilityCodeHypervisorPresent, 4),
        ("features", WHvCapabilityCodeFeatures, 8),
        ("extended_exits", WHvCapabilityCodeExtendedVmExits, 8),
        (
            "exception_exit_bitmap",
            WHvCapabilityCodeExceptionExitBitmap,
            8,
        ),
        ("processor_vendor", WHvCapabilityCodeProcessorVendor, 4),
        ("processor_features", WHvCapabilityCodeProcessorFeatures, 8),
        (
            "processor_clock_hz",
            WHvCapabilityCodeProcessorClockFrequency,
            8,
        ),
        (
            "interrupt_clock_hz",
            WHvCapabilityCodeInterruptClockFrequency,
            8,
        ),
    ] {
        let mut value = 0u64;
        let mut written = 0;
        // SAFETY: the destination holds either a 32- or 64-bit scalar.
        let hr = unsafe { WHvGetCapability(code, (&raw mut value).cast(), size, &mut written) };
        let field = if hr != 0 || written != size {
            format!("'unavailable hr={hr:#010x} bytes={written}'")
        } else if size == 4 || key.ends_with("_hz") {
            value.to_string()
        } else {
            format!("'{value:#018x}'")
        };
        writeln!(details, "{key} = {field}").unwrap();
    }
    details.push('}');
    details
}

#[derive(Clone)]
pub struct Counters {
    pub values: [Option<u64>; NAMES.len()],
    pub issues: String,
}

impl Counters {
    fn empty() -> Self {
        Self {
            values: [None; NAMES.len()],
            issues: String::new(),
        }
    }

    fn issue(&mut self, message: &str) {
        if !message.is_empty() {
            if !self.issues.is_empty() {
                self.issues.push('|');
            }
            self.issues.push_str(message);
        }
    }

    fn decode(&mut self, name: &str, offset: usize, words: &[u64], hr: i32, written: u32) {
        let bytes = written as usize;
        if hr != 0 || bytes != size_of_val(words) {
            self.issue(&format!("{name} hr={hr:#010x} bytes={bytes}"));
        }
        if hr != 0 || bytes > size_of_val(words) || !bytes.is_multiple_of(8) {
            return;
        }
        for (i, &value) in words[..bytes / 8].iter().enumerate() {
            self.values[offset + i] = Some(value);
        }
    }

    pub fn read(vm: &Vm) -> Self {
        let mut snapshot = Self::empty();
        let Some(get) = query() else {
            snapshot.issue("no VP counter API");
            return snapshot;
        };
        let mut words = [0u64; NAMES.len() - 5];
        for (name, set, offset, len) in [
            ("runtime", WHvProcessorCounterSetRuntime, 0, 2),
            ("events", WHvProcessorCounterSetEvents, 2, 3),
            (
                "intercepts",
                WHvProcessorCounterSetIntercepts,
                5,
                words.len(),
            ),
        ] {
            let mut written = 0;
            let buf = &mut words[..len];
            // SAFETY: the aligned buffer covers this counter set, and the
            // shared borrow excludes Vm::run and partition destruction.
            let hr = unsafe {
                get(
                    vm.handle,
                    0,
                    set,
                    buf.as_mut_ptr().cast(),
                    size_of_val(buf) as u32,
                    &mut written,
                )
            };
            snapshot.decode(name, offset, buf, hr, written);
        }
        snapshot
    }

    // Convert time units after subtraction. Unexpected resets invalidate
    // just the affected fields.
    pub fn since(mut self, before: &Self) -> Self {
        self.issue(&before.issues);
        for (i, name) in NAMES.iter().enumerate() {
            if let (Some(a), Some(b)) = (before.values[i], self.values[i]) {
                let scale = if name.ends_with("_ns") { 100 } else { 1 };
                self.values[i] = b.checked_sub(a).and_then(|n| n.checked_mul(scale));
                if self.values[i].is_none() {
                    self.issue(&format!("{name} invalid delta"));
                }
            } else {
                self.values[i] = None;
            }
        }
        self
    }

    pub fn add_boot(&mut self, next: Self) {
        self.issue(&next.issues);
        for (i, name) in NAMES.iter().enumerate() {
            self.values[i] = match (self.values[i], next.values[i]) {
                (Some(a), Some(b)) => {
                    let sum = a.checked_add(b);
                    if sum.is_none() {
                        self.issue(&format!("{name} overflow"));
                    }
                    sum
                }
                _ => None,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_sets_errors_and_real_zero_are_distinct() {
        let mut s = Counters::empty();
        s.decode("events", 2, &[0, 8, 11], 0, 16);
        s.decode("runtime", 0, &[1, 2], -1, 16);
        assert_eq!(&s.values[..5], &[None, None, Some(0), Some(8), None]);
        assert!(s.issues.contains("events hr=0x00000000 bytes=16"));
        assert!(s.issues.contains("runtime hr=0xffffffff"));
        for size in [7, 24] {
            s.decode("runtime", 0, &[5, 6], 0, size);
            assert_eq!(&s.values[..2], &[None, None]);
        }
    }

    #[test]
    fn subtract_within_each_vp_then_sum_without_filling_gaps() {
        let snap = |n, count| {
            let mut s = Counters::empty();
            s.values[0] = Some(n);
            s.values[2] = count;
            s.decode("intercepts", 5, &[n, n], 0, 16);
            s
        };
        let mut a = snap(104, Some(6)).since(&snap(100, Some(3)));
        assert_eq!(a.values[0], Some(400));
        assert_eq!(a.values[2], Some(3));
        assert_eq!(&a.values[5..7], &[Some(4), Some(400)]);
        let b = snap(9, None).since(&snap(1, Some(2)));
        a.add_boot(b);
        assert_eq!((a.values[0], a.values[2]), (Some(1200), None));
        let d = snap(2, Some(4)).since(&snap(3, Some(4)));
        assert_eq!((d.values[0], d.values[2]), (None, Some(0)));
        assert!(d.issues.contains("invalid delta"));
    }
}
