//! One WHP partition, a single synchronous VP and page-aligned backing
//! memory. A mutable borrow of the backing cannot outlive a call to run().
mod cache;
pub(crate) mod counters;
pub(crate) mod dirty;
use crate::abi::*;
pub(crate) use cache::{CodeCache, Occupancy, Snapshot};
use std::{mem::size_of_val, ptr, slice};
use windows_sys::Win32::System::{Hypervisor::*, Memory::*};

const IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/runtime.exe"));

fn put64(mem: &mut [u8], at: usize, value: u64) {
    mem[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

pub(crate) fn vectors() -> Vectors {
    let vectors = env!("MISA_VECTORS").parse::<usize>().unwrap();
    // SAFETY: the build checks this range. Vectors consists entirely of
    // little-endian u64s and the embedded image need not be aligned.
    unsafe {
        IMAGE
            .as_ptr()
            .add(vectors)
            .cast::<Vectors>()
            .read_unaligned()
    }
}

fn install_x64(mem: &mut [u8], handler: u64, mapped: usize, sv39: bool) {
    mem[RUNTIME..RUNTIME + IMAGE.len()].copy_from_slice(IMAGE);

    // PML4[0] always owns the runtime direct map. RV64 data accesses
    // use only PML4[1], whose private PDPT starts the sparse pool.
    put64(mem, 0x1000, 0x2003);
    if sv39 {
        put64(mem, 0x1008, SHADOW as u64 | 3);
    } else {
        for i in 0..4 {
            put64(mem, 0x2000 + 8 * i, (0x3000 + i * PAGE) as u64 | 3);
        }
        for i in 0..SHADOW_TABLES {
            put64(mem, 0x3000 + 8 * i, (SHADOW + i * PAGE) as u64 | 3);
        }
    }
    // 2 MiB pages directly map partition RAM above the guest window.
    put64(mem, 0x2000 + 4 * 8, 0x7003);
    for i in 0..mapped / (2 << 20) {
        put64(mem, 0x7000 + 8 * i, ((i as u64) << 21) | 0x83);
    }
    put64(mem, GDT + 8, 0x00af_9b00_0000_ffff);
    put64(mem, GDT + 16, 0x00cf_9300_0000_ffff);
    // IDT vector 14, present 64-bit interrupt gate using CS=8.
    let gate = IDT + 14 * 16;
    put64(
        mem,
        gate,
        (handler & 0xffff) | 0x8e00_0008_0000 | ((handler & 0xffff_0000) << 32),
    );
    put64(mem, gate + 8, handler >> 32);
}

/// Publish one complete L1 entry while the virtual processor is stopped.
pub(crate) fn publish(mem: &mut [u8], key: u64, target: u64) {
    let slot = dispatch_slot(key);
    put64(mem, slot, key);
    put64(mem, slot + 8, target);
}

fn check(name: &str, hr: i32) -> Result<(), String> {
    if hr < 0 {
        return Err(format!("{name} failed with HRESULT {hr:#010x}"));
    }
    Ok(())
}

struct Backing {
    mem: *mut u8,
    size: usize,
}

impl Backing {
    fn new(size: usize) -> Result<Self, String> {
        // SAFETY: reserve and commit private, zero-filled pages in this process.
        let mem =
            unsafe { VirtualAlloc(ptr::null(), size, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        if mem.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(Self {
            mem: mem.cast(),
            size,
        })
    }

    fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: the exclusive VM borrow excludes running the only VP.
        unsafe { slice::from_raw_parts_mut(self.mem, self.size) }
    }
}

impl Drop for Backing {
    fn drop(&mut self) {
        // SAFETY: the owning VM destroys the partition before dropping fields.
        unsafe { VirtualFree(self.mem.cast(), 0, MEM_RELEASE) };
    }
}

/// Moved between two partitions. Never exposed to the code publisher.
pub(crate) struct Frozen(Backing);

#[cfg(test)]
impl Frozen {
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: the frozen allocation is immutable for its entire lifetime.
        unsafe { slice::from_raw_parts(self.0.mem, self.0.size) }
    }
}

pub struct Vm {
    handle: WHV_PARTITION_HANDLE,
    main: Backing,
    local: Option<Backing>,
    frozen: Option<Frozen>,
    has_vp: bool,
    writes: dirty::Writes,
}

impl Vm {
    pub fn new(ram_bytes: usize, cache: CacheMode) -> Result<Self, String> {
        Self::with_frozen(ram_bytes, cache, None)
    }

    pub(crate) fn with_frozen(
        ram_bytes: usize,
        cache: CacheMode,
        frozen: Option<Frozen>,
    ) -> Result<Self, String> {
        let end = RAM + ram_bytes;
        let extra = cache.layout().map_or(0, CacheLayout::size);
        if let Some(f) = &frozen
            && (cache != CacheMode::ArmDisk || f.0.size != extra)
        {
            return Err("incompatible retained L2 layout".into());
        }
        let size = end + extra + frozen.as_ref().map_or(0, |f| f.0.size);
        // One x64 page directory backs the runtime's direct mapping.
        assert!(size.is_multiple_of(2 << 20) && size <= 1 << 30);
        let mut present = 0u32;
        let mut written = 0;
        // SAFETY: WHP writes a BOOL and a byte count to the two locals.
        unsafe {
            check(
                "WHvGetCapability",
                WHvGetCapability(
                    WHvCapabilityCodeHypervisorPresent,
                    (&raw mut present).cast(),
                    4,
                    &mut written,
                ),
            )?;
        }
        if present == 0 {
            return Err("WHP reports no active hypervisor. Check Windows Hypervisor Platform and hardware virtualization.".into());
        }
        let mut vm = Self {
            handle: 0,
            main: Backing::new(end)?,
            local: cache.layout().map(|l| Backing::new(l.size())).transpose()?,
            frozen,
            has_vp: false,
            writes: dirty::Writes::default(),
        };
        // SAFETY: WHP copies the property synchronously. Drop handles partial
        // initialization and releases the partition before freeing its RAM.
        unsafe {
            check("WHvCreatePartition", WHvCreatePartition(&mut vm.handle))?;
            let count = 1u32;
            check(
                "WHvSetPartitionProperty",
                WHvSetPartitionProperty(
                    vm.handle,
                    WHvPartitionPropertyCodeProcessorCount,
                    (&raw const count).cast(),
                    4,
                ),
            )?;
            // Leave exception exits disabled so the VP's IDT receives #PF.
            check("WHvSetupPartition", WHvSetupPartition(vm.handle))?;
            let rx = WHvMapGpaRangeFlagRead | WHvMapGpaRangeFlagExecute;
            let rw = WHvMapGpaRangeFlagRead | WHvMapGpaRangeFlagWrite;
            let map = |mem: *mut u8, gpa: usize, bytes: usize, flags| {
                check(
                    "WHvMapGpaRange",
                    WHvMapGpaRange(vm.handle, mem.cast(), gpa as u64, bytes as u64, flags),
                )
            };
            for (start, end, flags) in [
                (0, RUNTIME, rw),
                (RUNTIME, DISPATCH_TABLE, rx),
                (DISPATCH_TABLE, CODE_CACHE, rw),
                (CODE_CACHE, SHADOW, rx),
                (SHADOW, end, rw),
            ] {
                map(vm.main.mem.add(start), start, end - start, flags)?;
            }
            if let Some(layout) = cache.layout() {
                // Retained code keeps its exact GPA. New publications go above it.
                let code = layout.code_offset();
                let mut gpa = end;
                for region in vm.frozen.iter().map(|f| &f.0).chain(&vm.local) {
                    map(region.mem, gpa, code, WHvMapGpaRangeFlagRead)?;
                    map(region.mem.add(code), gpa + code, layout.code, rx)?;
                    gpa += region.size;
                }
                assert_eq!(gpa, size);
            }
            check(
                "WHvCreateVirtualProcessor",
                WHvCreateVirtualProcessor(vm.handle, 0, 0),
            )?;
            vm.has_vp = true;
        }
        Ok(vm)
    }

    pub fn memory(&mut self) -> &mut [u8] {
        self.main.bytes()
    }

    pub fn storage(&mut self) -> (&mut [u8], &mut [u8]) {
        (
            self.main.bytes(),
            self.local.as_mut().map_or(&mut [], Backing::bytes),
        )
    }

    fn local_base(&self) -> usize {
        self.main.size + self.frozen.as_ref().map_or(0, |f| f.0.size)
    }

    pub fn install_x64(&mut self, handler: u64) {
        let mapped = self.local_base() + self.local.as_ref().map_or(0, |l| l.size);
        install_x64(self.memory(), handler, mapped, false);
    }

    pub fn install_sv39(&mut self, handler: u64) {
        let mapped = self.local_base() + self.local.as_ref().map_or(0, |l| l.size);
        install_x64(self.memory(), handler, mapped, true);
    }

    pub fn code_cache(&self, cache: CacheMode, first_free: usize) -> CodeCache {
        CodeCache::new(cache, self.local_base(), first_free)
    }

    pub(crate) fn freeze(mut self) -> Result<Frozen, String> {
        if self.frozen.is_some() {
            return Err("cannot retain a second generation".into());
        }
        self.close()?;
        let local = self.local.take().ok_or("missing L2 backing")?;
        Ok(Frozen(local))
    }

    #[cfg(test)]
    pub fn frozen(&self) -> Option<&Frozen> {
        self.frozen.as_ref()
    }

    fn registers<const N: usize>(
        &mut self,
        regs: [(WHV_REGISTER_NAME, WHV_REGISTER_VALUE); N],
    ) -> Result<(), String> {
        let names = regs.map(|(name, _)| name);
        let values = regs.map(|(_, value)| value);
        // SAFETY: both arrays contain N entries and stay live through the call.
        unsafe {
            check(
                "WHvSetVirtualProcessorRegisters",
                WHvSetVirtualProcessorRegisters(
                    self.handle,
                    0,
                    names.as_ptr(),
                    N as u32,
                    values.as_ptr(),
                ),
            )
        }
    }

    pub fn start(
        &mut self,
        dispatch: u64,
        trap: u64,
        helper: u64,
        instruction: u64,
    ) -> Result<(), String> {
        let segment = |selector, attributes| WHV_REGISTER_VALUE {
            Segment: WHV_X64_SEGMENT_REGISTER {
                Base: 0,
                Limit: u32::MAX,
                Selector: selector,
                Anonymous: WHV_X64_SEGMENT_REGISTER_0 {
                    Attributes: attributes,
                },
            },
        };
        let table = |offset: usize, limit| WHV_REGISTER_VALUE {
            Table: WHV_X64_TABLE_REGISTER {
                Base: (HIGH + offset) as u64,
                Limit: limit,
                ..Default::default()
            },
        };
        let data = segment(16, 0xc093);
        self.registers([
            (WHvX64RegisterCr0, reg(0x8001_0033)), // paging and supervisor write protection
            (WHvX64RegisterCr3, reg(0x1000)),
            (WHvX64RegisterCr4, reg(0x620)), // PAE, OSFXSR, OSXMMEXCPT
            (WHvX64RegisterEfer, reg(0xd00)), // long mode and NX
            (WHvX64RegisterRip, reg(dispatch)),
            (WHvX64RegisterRflags, reg(2)),
            (WHvX64RegisterRsp, reg((HIGH + STACK_TOP) as u64)),
            (WHvX64RegisterRbx, reg((HIGH + TLB) as u64)),
            (WHvX64RegisterRsi, reg(instruction)),
            (WHvX64RegisterR12, reg(helper)),
            (WHvX64RegisterR13, reg(trap)),
            (WHvX64RegisterR14, reg(dispatch)),
            (WHvX64RegisterR15, reg((HIGH + STATE) as u64)),
            (WHvX64RegisterGdtr, table(GDT, 23)),
            (WHvX64RegisterIdtr, table(IDT, 4095)),
            (WHvX64RegisterCs, segment(8, 0xa09b)),
            (WHvX64RegisterSs, data),
            (WHvX64RegisterDs, data),
            (WHvX64RegisterEs, data),
        ])
    }

    pub fn redispatch(&mut self, dispatch: u64) -> Result<(), String> {
        self.registers([(WHvX64RegisterRip, reg(dispatch))])
    }

    pub fn run(&mut self) -> Result<u8, String> {
        let mut exit = WHV_RUN_VP_EXIT_CONTEXT::default();
        // SAFETY: the VP is stopped on entry and the context buffer has the
        // SDK-defined size. Only read the active union member for each exit.
        unsafe {
            check(
                "WHvRunVirtualProcessor",
                WHvRunVirtualProcessor(
                    self.handle,
                    0,
                    (&raw mut exit).cast(),
                    size_of_val(&exit) as u32,
                ),
            )?;
            let rip = exit.VpContext.Rip;
            if exit.ExitReason == WHvRunVpExitReasonX64IoPortAccess {
                let port = exit.Anonymous.IoPortAccess.PortNumber;
                if port == u16::from(SYNC_MMIO) {
                    // Only this exit resumes in place. Skip the two-byte
                    // OUT imm8, AL without unwinding the refill or #PF frame.
                    self.redispatch(rip + 2)?;
                }
                return u8::try_from(port).map_err(|_| format!("invalid I/O port {port:#x}"));
            }
            if exit.ExitReason == WHvRunVpExitReasonMemoryAccess {
                let m = exit.Anonymous.MemoryAccess;
                return Err(format!(
                    "unexpected WHP memory exit at RIP {rip:#x}, GPA {:#x}, GVA {:#x}",
                    m.Gpa, m.Gva
                ));
            }
            Err(format!(
                "unexpected WHP exit {:#x} at RIP {rip:#x}",
                exit.ExitReason
            ))
        }
    }
}

fn reg(value: u64) -> WHV_REGISTER_VALUE {
    let mut register = WHV_REGISTER_VALUE::default();
    register.Reg64 = value;
    register
}

impl Vm {
    fn close(&mut self) -> Result<(), String> {
        // SAFETY: this instance exclusively owns the resources and the VP
        // cannot be running while drop holds the mutable borrow.
        unsafe {
            if self.has_vp {
                check(
                    "WHvDeleteVirtualProcessor",
                    WHvDeleteVirtualProcessor(self.handle, 0),
                )?;
                self.has_vp = false;
            }
            if self.handle != 0 {
                check("WHvDeletePartition", WHvDeletePartition(self.handle))?;
                self.handle = 0;
            }
        }
        Ok(())
    }
}

impl Drop for Vm {
    fn drop(&mut self) {
        let _ = self.close();
    }
}
