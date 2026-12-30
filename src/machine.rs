//! Single-hart machine. Supervisor guests own their page tables and code.
use crate::{
    abi::*,
    elf::Image,
    jit,
    sv32::{self, *},
    whp::{self, CodeCache, Vm},
};

pub const ROOT: usize = PAGE;
pub const CODE_PT: usize = 2 * PAGE;
pub const DATA_PT: usize = 3 * PAGE;
const ROM: usize = 4 * PAGE;
pub const DATA: usize = 5 * PAGE;
pub const OTHER: usize = 6 * PAGE;
pub const DATA_VA: usize = 0x4000_0000;
// Terminal guest handler. Read the saved trap state into t0..t2, then
// stop at EBREAK so the host can verify what the guest observed.
const HANDLER: [u32; 4] = [0x1410_22f3, 0x1420_2373, 0x1430_23f3, 0x0010_0073];
const VECTOR_OFFSET: usize = PAGE - size_of_val(&HANDLER);

fn setup_x64(vm: &mut Vm, backend: Backend, sbi: bool, cache: CacheMode) -> (u64, u64, u64, u64) {
    let v = whp::vectors();
    let handler = if backend == Backend::ShadowFull {
        v.full_handler
    } else {
        v.handler
    };
    vm.install_x64(handler);
    let helper = if backend == Backend::Shadow {
        v.clear_shadow
    } else {
        v.soft_refill
    };
    let dispatch = if cache == CacheMode::Reuse {
        v.reuse_dispatch
    } else if sbi {
        v.sbi_dispatch
    } else {
        v.dispatch
    };
    (dispatch, v.trap, helper, v.instruction)
}

fn ram(mem: &mut [u8]) -> &mut [u32] {
    // SAFETY: VirtualAlloc is page aligned, as are the offset and length.
    let end = RAM + cpu(mem).ram_bytes();
    let bytes = &mut mem[RAM..end];
    unsafe { std::slice::from_raw_parts_mut(bytes.as_mut_ptr().cast(), bytes.len() / 4) }
}

fn cpu(mem: &mut [u8]) -> &mut Cpu {
    // SAFETY: Cpu is repr(C) with only integer fields, STATE is page aligned.
    let bytes = &mut mem[STATE..STATE + size_of::<Cpu>()];
    unsafe { &mut *bytes.as_mut_ptr().cast() }
}

pub fn pte(pa: usize, flags: u32) -> u32 {
    ((pa as u32 >> 12) << 10) | V | flags
}

fn setup_guest(mem: &mut [u8], program: &[u32]) {
    *cpu(mem) = Cpu {
        pc: CODE_VA,
        satp: MODE | (ROOT / PAGE) as u32,
        stvec: CODE_VA + VECTOR_OFFSET as u32,
        vector_set: 1,
        blocks_left: BLOCK_LIMIT,
        ..Cpu::default()
    };
    let words = ram(mem);
    words[ROOT / 4] = pte(CODE_PT, 0);
    words[ROOT / 4 + (DATA_VA >> 22)] = pte(DATA_PT, 0);
    words[CODE_PT / 4 + CODE_VA as usize / PAGE] = pte(ROM, X | R);
    words[DATA_PT / 4] = pte(DATA, R | W);
    words[DATA_PT / 4 + 1] = pte(DATA, R); // read-only alias
    words[DATA_PT / 4 + 2] = pte(DATA_PT, R | W); // for the remap demo
    words[OTHER / 4] = 42;
    words[ROM / 4..ROM / 4 + program.len()].copy_from_slice(program);
    words[(ROM + VECTOR_OFFSET) / 4..(ROM + PAGE) / 4].copy_from_slice(&HANDLER);
}

pub struct Machine {
    vm: Vm,
    dispatch: u64,
    trap: u64,
    backend: Backend,
    profile: jit::Profile,
    cache: CodeCache,
    emitted: usize,
    whp_returns: usize,
    pub translations: usize,
}

impl Machine {
    pub(crate) fn partition_mut(&mut self) -> &mut Vm {
        &mut self.vm
    }

    pub(crate) fn partition(&self) -> &Vm {
        &self.vm
    }

    pub fn new(program: &[u32], backend: Backend) -> Result<Self, String> {
        if program.is_empty() || program.len() > VECTOR_OFFSET / 4 {
            return Err("program must fit before the code page's trap vector".into());
        }
        Self::start(
            backend,
            jit::Profile::Builtin,
            RAM_SIZE,
            CacheMode::Classic,
            |mem| setup_guest(mem, program),
        )
    }

    pub fn from_image(image: &Image, backend: Backend) -> Result<Self, String> {
        let profile = if image.supervisor {
            jit::Profile::Supervisor
        } else {
            jit::Profile::Elf
        };
        Self::start(backend, profile, RAM_SIZE, CacheMode::Classic, |mem| {
            *cpu(mem) = image.initial_cpu();
            image.install(ram(mem));
        })
    }

    pub fn sbi(
        backend: Backend,
        initial: Cpu,
        cache: CacheMode,
        install: impl FnOnce(&mut [u8]),
    ) -> Result<Self, String> {
        assert!(initial.config.has_sbi());
        Self::start(
            backend,
            jit::Profile::Sbi,
            initial.ram_bytes(),
            cache,
            |mem| {
                *cpu(mem) = initial;
                install(&mut mem[RAM..RAM + initial.ram_bytes()]);
            },
        )
    }

    fn start(
        backend: Backend,
        profile: jit::Profile,
        ram_bytes: usize,
        cache: CacheMode,
        setup: impl FnOnce(&mut [u8]),
    ) -> Result<Self, String> {
        let mut vm = Vm::new(ram_bytes, cache)?;
        let (dispatch, trap, helper, instruction) =
            setup_x64(&mut vm, backend, profile == jit::Profile::Sbi, cache);
        setup(vm.memory());
        cpu(vm.memory()).tlb_mask = backend.entries().saturating_sub(1) as u32;
        cpu(vm.memory()).full_shadow = u32::from(backend == Backend::ShadowFull);
        vm.start(dispatch, trap, helper, instruction)?;
        let cache = vm.code_cache(cache, CODE_CACHE);
        Ok(Self {
            vm,
            dispatch,
            trap,
            backend,
            profile,
            cache,
            emitted: 0,
            whp_returns: 0,
            translations: 0,
        })
    }

    pub fn cpu(&mut self) -> &mut Cpu {
        cpu(self.vm.memory())
    }

    pub fn ram(&mut self) -> &mut [u32] {
        ram(self.vm.memory())
    }

    fn tracker(&mut self) -> &ShadowTracker {
        // SAFETY: the VP is stopped. TRACKER is page aligned and the
        // tracker contains only integers, initialized to zero by VirtualAlloc.
        let bytes = &self.vm.memory()[TRACKER..TRACKER + size_of::<ShadowTracker>()];
        unsafe { &*bytes.as_ptr().cast::<ShadowTracker>() }
    }

    // Check a completed global fence outside the benchmark timer.
    pub fn verify_cleared(&mut self, addresses: impl Iterator<Item = u32>) -> Result<(), String> {
        if self.tracker() != &ShadowTracker::default() {
            return Err("nonempty shadow tracker after fence".into());
        }
        let mem = self.vm.memory();
        if self.backend.is_shadow() {
            for va in addresses {
                let slot = SHADOW + (va as usize / PAGE) * 8;
                if mem[slot..slot + 8] != [0; 8] {
                    return Err(format!("stale shadow entry for {va:#010x}"));
                }
            }
        } else {
            let end = TLB + self.backend.entries() * size_of::<Entry>();
            if mem[TLB..end].iter().any(|&b| b != 0) {
                return Err("nonempty software TLB after fence".into());
            }
        }
        Ok(())
    }

    pub fn code_bytes(&self) -> usize {
        self.emitted
    }

    pub fn code_flushes(&self) -> usize {
        self.cache.flushes
    }

    // Explicit pretranslation for benchmarks. During normal execution
    // fetch failures instead become architectural traps.
    pub fn translate(&mut self, pc: u32, clear_prefix: bool) -> Result<(), String> {
        self.compile(pc, clear_prefix, false)
            .map_err(|cause| format!("instruction fetch failed at {pc:#010x}, scause={cause}"))
    }

    fn compile(&mut self, pc: u32, clear_prefix: bool, step: bool) -> Result<(), u32> {
        if pc & 3 != 0 {
            return Err(0);
        }
        let backend = self.backend;
        let profile = self.profile;
        let cpu = *self.cpu();
        let (bytes, writes) = self.vm.ram_io();
        let words = object::pod::slice_from_all_bytes_mut::<u32>(bytes).expect("aligned RAM");
        let fetch = if writes.ram.0.is_empty() {
            sv32::walk(words, &cpu, pc, Access::Fetch)
        } else {
            sv32::translate_tracking(words, &cpu, pc, Access::Fetch, false, |at| {
                writes.ram.mark(at..at + 4);
            })
        }?;
        let remapped = cpu.satp & MODE != 0 && fetch.pa != pc as usize;
        let start = fetch.pa / 4;
        let remaining = (PAGE - fetch.pa % PAGE) / 4;
        let count = if step { 1 } else { remaining };
        let (mut code, consumed) =
            jit::translate(pc, &words[start..start + count], backend, profile);
        self.cpu().sv32_fetch |= u32::from(remapped);
        if clear_prefix {
            code.splice(..0, jit::clear_prefix(backend));
        }
        debug_assert!(!step || !self.cache.reuse());
        self.cache
            .install(
                self.vm.storage(),
                pc.into(),
                &code,
                fetch.pa..fetch.pa + 4 * consumed,
            )
            .expect("RV32 block exceeds code cache");
        self.emitted += code.len();
        self.translations += 1;
        Ok(())
    }

    pub fn redispatch(&mut self) -> Result<(), String> {
        self.vm.redispatch(self.dispatch)
    }

    // A timed benchmark calls this once and requires BREAK.
    pub fn enter(&mut self) -> Result<u8, String> {
        self.whp_returns += 1;
        match self.vm.run()? {
            port @ (TRANSLATE | BREAK | BUDGET | TRAP | RESULT | SBI | TIMER_ENABLED | MMIO) => {
                Ok(port)
            }
            BUG => Err("unexpected fault or panic in Ring 0 runtime".into()),
            port => Err(format!("unknown runtime exit port {port:#x}")),
        }
    }

    pub fn translation_miss(&mut self, step: bool) -> Result<(), String> {
        let pc = self.cpu().pc;
        if let Err(cause) = self.compile(pc, false, step) {
            let cpu = self.cpu();
            // A fetch fault consumes one diagnostic step even if
            // the trap vector itself can never be fetched.
            cpu.blocks_left -= 1;
            cpu.scause = cause;
            cpu.stval = pc;
            self.vm.redispatch(self.trap)
        } else {
            self.redispatch()
        }
    }

    pub fn whp_returns(&self) -> usize {
        self.whp_returns
    }

    pub fn counters(&self) -> String {
        format!(
            "translations={} bytes={} flushes={} whp_returns={}",
            self.translations,
            self.emitted,
            self.code_flushes(),
            self.whp_returns
        )
    }

    fn execute<const STEP: bool>(&mut self) -> Result<Option<Outcome>, String> {
        loop {
            match self.enter()? {
                BREAK => return Ok(Some(Outcome::Break)),
                TRAP => return Ok(Some(Outcome::Trap)),
                RESULT => return Ok(Some(Outcome::Result(self.cpu().x[10]))),
                BUDGET => return Ok(None),
                TRANSLATE => self.translation_miss(STEP)?,
                _ => unreachable!(),
            }
        }
    }

    // A fresh diagnostic machine uses single-instruction blocks throughout.
    // Exhaustion is checked before fetching or translating the next PC.
    #[cfg(test)]
    pub fn step(&mut self) -> Result<Option<Outcome>, String> {
        self.cpu().blocks_left = 1;
        self.redispatch()?;
        self.execute::<true>()
    }

    pub fn run(mut self) -> Result<Report, String> {
        let outcome = self
            .execute::<false>()?
            .ok_or("guest block limit reached")?;
        Ok(Report {
            outcome,
            cpu: *self.cpu(),
            ram: self.ram().to_vec(),
            translations: self.translations,
            code_bytes: self.code_bytes(),
            flushes: self.code_flushes(),
            whp_returns: self.whp_returns,
        })
    }
}

#[derive(Debug)]
pub struct Report {
    pub outcome: Outcome,
    pub flushes: usize,
    pub cpu: Cpu,
    pub ram: Vec<u32>,
    pub translations: usize,
    pub code_bytes: usize,
    pub whp_returns: usize,
}

impl Report {
    pub fn compare(&self, other: &Self) -> Result<(), String> {
        if self.outcome != other.outcome {
            return Err(format!(
                "outcome mismatch: {:?} vs {:?}",
                self.outcome, other.outcome
            ));
        }
        compare_state(&self.cpu, &self.ram, &other.cpu, &other.ram)
    }
}

pub fn compare_state(cpu: &Cpu, ram: &[u32], other: &Cpu, other_ram: &[u32]) -> Result<(), String> {
    if cpu.guest_state() != other.guest_state() {
        return Err(format!("guest state mismatch: {cpu:#x?} vs {other:#x?}"));
    }
    if ram.len() != other_ram.len() {
        return Err("guest RAM sizes differ".into());
    }
    if let Some(i) = ram.iter().zip(other_ram).position(|(a, b)| a != b) {
        return Err(format!(
            "RAM mismatch at PA {:#x}: {:#x} vs {:#x}",
            i * 4,
            ram[i],
            other_ram[i]
        ));
    }
    Ok(())
}

// Serialize hardware tests to avoid concurrent WHP partition setup.
#[cfg(test)]
pub static WHP: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    fn check_all(program: &[u32], check: impl Fn(Backend, &Report)) {
        let mut first: Option<Report> = None;
        for backend in Backend::BENCH {
            let report = Machine::new(program, backend).unwrap().run().unwrap();
            check(backend, &report);
            if let Some(reference) = &first {
                reference.compare(&report).unwrap();
            } else {
                first = Some(report);
            }
        }
    }

    #[test]
    #[ignore = "requires an active WHP hypervisor"]
    fn sbi_recycles_code_without_leaving_stale_targets_or_exposing_cache_ram() {
        let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
        for mib in [64, 512] {
            let size = mib << 20;
            let initial = Cpu {
                pc: (size - 4) as u32,
                config: Rv32Config::sbi(size as u32, false),
                deadline: u64::MAX,
                blocks_left: 1,
                ..Cpu::default()
            };
            let mut vm = Machine::sbi(Backend::Shadow, initial, CacheMode::Reuse, |ram| {
                assert_eq!(ram.len(), size);
                ram[size - 4..].copy_from_slice(&0x0010_0073_u32.to_le_bytes()); // ebreak
                ram[..4].copy_from_slice(&0x6f_u32.to_le_bytes()); // spin
            })
            .unwrap();
            assert_eq!(vm.ram().len() * 4, size);
            assert!(vm.translate(size as u32, false).is_err());
            vm.translate(initial.pc, false).unwrap();
            vm.cache.exhaust(mib == 64);
            vm.translate(0, false).unwrap();
            assert_eq!(vm.code_flushes(), 1);
            assert_eq!(vm.enter().unwrap(), TRANSLATE);
            assert_eq!(vm.cpu().reuse.hits, 0);
            vm.translation_miss(false).unwrap();
            assert_eq!(vm.enter().unwrap(), TRAP);
            assert_eq!(vm.cpu().scause, 3);
        }
    }

    #[test]
    #[ignore = "requires an active WHP hypervisor"]
    fn demos() {
        let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
        for name in crate::demo::NAMES {
            crate::demo::run(name, &Backend::BENCH).unwrap();
        }
    }

    #[test]
    #[ignore = "requires WHP with dirty-page tracking"]
    fn dirty_epochs_separate_vp_pte_and_host_writes() {
        let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
        for backend in [Backend::Shadow, Backend::Tlb256] {
            let mut m = Machine::new(crate::demo::SUM, backend).unwrap();
            m.vm.track().unwrap();
            m.translate(CODE_VA, false).unwrap();
            let first = m.vm.take_dirty().unwrap();
            assert_eq!(first.host.ram.0[0], 1 << (CODE_PT / PAGE));
            let (ram, host) = m.vm.ram_io();
            ram[OTHER] = 1;
            host.ram.mark(OTHER..OTHER + 1);
            assert_eq!(m.execute::<false>().unwrap(), Some(Outcome::Break));
            let next = m.vm.take_dirty().unwrap();
            assert_ne!(next.vp.0[0] & (1 << (DATA / PAGE)), 0);
            assert_ne!(next.host.ram.0[0] & (1 << (OTHER / PAGE)), 0);
            let empty = m.vm.take_dirty().unwrap();
            assert_eq!(
                empty.vp.count() + empty.host.ram.count() + empty.host.disk.count(),
                0
            );
        }
    }

    #[test]
    #[ignore = "requires an active WHP hypervisor"]
    fn sampled_fault_controls() {
        use crate::whp::counters::{Counters, NAMES};
        let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
        for backend in [Backend::Shadow, Backend::Tlb256] {
            for (name, program, denied) in [
                ("sum", crate::demo::SUM, 0),
                ("protect", crate::demo::PROTECT, 1),
            ] {
                let mut m = Machine::new(program, backend).unwrap();
                let before = Counters::read(m.partition());
                assert_eq!(m.execute::<false>().unwrap(), Some(Outcome::Break));
                let delta = Counters::read(m.partition()).since(&before);
                let c = *m.cpu();
                assert_eq!(c.faults, if backend.is_shadow() { 2 } else { 0 });
                assert_eq!(c.page_faults, [0, 0, denied]);
                assert_eq!(m.whp_returns(), m.translations + 1);
                // Event reporting depends on the host. The known counts above
                // remain valid even if WHP reports zero or lacks a field.
                println!(
                    "{name} {} local={} guest={denied} returns={} {}",
                    backend.name(),
                    c.faults,
                    m.whp_returns(),
                    delta.issues
                );
                for (field, value) in NAMES.iter().zip(delta.values) {
                    if matches!(
                        *field,
                        "vp_page_faults"
                            | "intercept_page_faults"
                            | "intercept_nested_page_faults"
                            | "intercept_io"
                    ) {
                        println!("  {field} {value:?}");
                    }
                }
            }
        }
    }

    #[test]
    #[ignore = "requires an active WHP hypervisor"]
    fn misaligned_access_traps_before_touching_memory() {
        let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
        for (word, cause) in [(0x0015_2583, 4), (0x00a5_20a3, 6)] {
            check_all(&[0x4000_0537, word, 0x0010_0073], |_, result| {
                assert_eq!(result.cpu.x[5..8], [CODE_VA + 4, cause, 0x4000_0001]);
                assert_eq!((result.cpu.faults, result.cpu.refills), (0, 0));
                assert_eq!(result.ram[DATA / 4], 0);
            });
        }
    }

    #[test]
    #[ignore = "requires an active WHP hypervisor"]
    fn load_into_x0_still_faults_and_address_wraps() {
        let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
        check_all(
            &[0x0010_0013, 0xffc0_2003, 0x0010_0073],
            |backend, result| {
                assert_eq!(result.cpu.x[0], 0);
                assert_eq!(result.cpu.x[5..8], [CODE_VA + 4, 13, 0xffff_fffc]);
                assert_eq!(result.cpu.faults, backend.is_shadow() as u32);
                assert_eq!(result.cpu.refills, 0);
            },
        );
    }

    #[test]
    #[ignore = "requires an active WHP hypervisor"]
    fn colliding_page_zero_and_writable_page_have_distinct_permissions() {
        let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
        // Both VPNs occupy slot zero for every TLB size. A refill must
        // replace both tags and preserve the offset within the new page.
        let program = [
            0x4000_0537, // lui a0,0x40000
            0x0000_2583, // lw a1,0(zero)
            0x06b5_2e23, // sw a1,124(a0)
            0x07c5_2603, // lw a2,124(a0)
            0x0000_2683, // lw a3,0(zero)
            0x00b0_2023, // sw a1,0(zero) -> denied
            0x0010_0073,
        ];
        let mut first: Option<Report> = None;
        for backend in Backend::BENCH {
            let mut vm = Machine::new(&program, backend).unwrap();
            vm.ram()[CODE_PT / 4] = pte(OTHER, R);
            let report = vm.run().unwrap();
            assert_eq!(report.cpu.x[11..14], [42, 42, 42]);
            assert_eq!(report.cpu.x[5..8], [CODE_VA + 20, 15, 0]);
            assert_eq!(report.ram[(DATA + 124) / 4], 42);
            assert_eq!(report.ram[CODE_PT / 4], pte(OTHER, R | A));
            assert_eq!(report.ram[DATA_PT / 4], pte(DATA, R | W | A | D));
            assert_eq!(report.cpu.refills, if backend.is_shadow() { 2 } else { 3 });
            if let Some(reference) = &first {
                reference.compare(&report).unwrap();
            } else {
                first = Some(report);
            }
        }
    }

    #[test]
    #[ignore = "requires an active WHP hypervisor"]
    fn shadow_fences_clear_only_populated_tables_and_invalidate_remaps() {
        let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
        let program = [
            0x4000_0537, // lui a0,0x40000
            0x0000_2583, // lw a1,0(zero)
            0x0005_2603, // lw a2,0(a0)
            0x00c5_2023, // sw a2,0(a0) upgrades an existing mapping
            0xffc0_2683, // lw a3,-4(zero)
            0x0010_0073,
            0x1200_0073,
            0x0010_0073, // fence, stop
            0x1200_0073,
            0x0010_0073, // empty fence, stop
        ];
        let addresses = [0, DATA_VA as u32, 0xffff_fffc];
        for backend in [Backend::Shadow, Backend::ShadowFull] {
            let mut vm = Machine::new(&program, backend).unwrap();
            let initial = *vm.cpu();
            let words = vm.ram();
            words[ROOT / 4 + 1023] = pte(DATA_PT, 0);
            words[CODE_PT / 4] = pte(OTHER, R);
            words[DATA_PT / 4 + 1023] = pte(OTHER, R);
            words[(OTHER + PAGE - 4) / 4] = 42;
            for i in [0, 6, 8] {
                vm.translate(CODE_VA + i * 4, false).unwrap();
            }
            assert_eq!(vm.enter().unwrap(), BREAK);
            assert_eq!(&vm.cpu().x[11..14], &[42, 0, 42]);
            assert_eq!(vm.cpu().refills, 4);
            let mut expected = ShadowTracker::default();
            if backend == Backend::Shadow {
                for va in addresses {
                    expected.mark(va);
                }
            }
            assert_eq!(vm.tracker(), &expected);
            // Place non-present sentinels at the far end of a populated
            // table and in an untouched table. Resetting Cpu keeps mappings.
            vm.vm.memory()[SHADOW + PAGE - 8] = 0x5a;
            vm.vm.memory()[SHADOW + PAGE] = 0x5a;
            vm.ram()[CODE_PT / 4] = pte(DATA, R);
            vm.ram()[DATA_PT / 4] = pte(OTHER, R | W);
            vm.ram()[DATA_PT / 4 + 1023] = pte(DATA, R);
            for i in [6, 8] {
                *vm.cpu() = Cpu {
                    pc: CODE_VA + i * 4,
                    ..initial
                };
                vm.redispatch().unwrap();
                assert_eq!(vm.enter().unwrap(), BREAK);
                assert_eq!(vm.cpu().invalidations, 1);
                vm.verify_cleared(addresses.into_iter()).unwrap();
                let mem = vm.vm.memory();
                assert_eq!(mem[SHADOW + PAGE - 8], 0);
                assert_eq!(
                    mem[SHADOW + PAGE],
                    if backend == Backend::Shadow { 0x5a } else { 0 }
                );
            }
            *vm.cpu() = initial;
            vm.redispatch().unwrap();
            assert_eq!(vm.enter().unwrap(), BREAK);
            assert_eq!(&vm.cpu().x[11..14], &[0, 42, 0]);
            assert_eq!(vm.cpu().refills, 4);
            assert_eq!(vm.tracker(), &expected);
        }
    }

    #[test]
    #[ignore = "requires an active WHP hypervisor"]
    fn denied_access_does_not_mark_a_shadow_table() {
        let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
        let mut vm = Machine::new(&[0x0000_2003], Backend::Shadow).unwrap();
        vm.translate(CODE_VA, false).unwrap();
        assert_eq!(vm.enter().unwrap(), TRANSLATE); // miss at the guest trap handler
        assert_eq!(vm.cpu().scause, 13);
        assert_eq!(vm.cpu().refills, 0);
        assert_eq!(vm.tracker(), &ShadowTracker::default());
    }

    #[test]
    #[ignore = "requires an active WHP hypervisor"]
    fn fence_clears_only_active_tlb_bytes() {
        let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
        for &backend in &Backend::ALL[1..] {
            let mut vm = Machine::new(&[0x1200_0073, 0x0010_0073], backend).unwrap();
            let end = TLB + backend.entries() * size_of::<Entry>();
            vm.vm.memory()[TLB - 1..=end].fill(0xff);
            vm.translate(CODE_VA, false).unwrap();
            assert_eq!(vm.enter().unwrap(), BREAK);
            let mem = vm.vm.memory();
            assert_eq!((mem[TLB - 1], mem[end]), (0xff, 0xff));
            assert!(mem[TLB..end].iter().all(|&b| b == 0));
        }
    }

    #[test]
    #[ignore = "requires an active WHP hypervisor"]
    fn execution_budget_bounds_a_cached_loop() {
        let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
        for backend in Backend::ALL {
            assert_eq!(
                Machine::new(&[0x0000_0063], backend)
                    .unwrap()
                    .run()
                    .unwrap_err(),
                "guest block limit reached"
            );
        }
    }
}
