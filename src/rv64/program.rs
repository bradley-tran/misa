use super::*;
use crate::{
    execution::{FlatVm, Plan, Services},
    sv39::{Context, Fetch, System},
};

pub(super) struct Machine {
    pub vm: FlatVm,
    plan: Plan,
    backend: Backend,
    rvc: bool,
    pub translations: usize,
    pub returns: usize,
}

// A normal block can use the rest of this physical page. Only a block
// starting on a split instruction may touch another page's accessed bit.
fn instruction_bytes<'a>(ram: &'a [u8], fetch: Fetch, split: &'a mut [u8; 4]) -> &'a [u8] {
    let at = fetch.pa as usize;
    let remaining = PAGE - at % PAGE;
    if fetch.suffix_plus_one != 0 {
        let second = fetch.suffix_plus_one as usize - 1;
        split[..2].copy_from_slice(&ram[at..at + 2]);
        split[2..].copy_from_slice(&ram[second..second + 2]);
        split
    } else {
        &ram[at..at + remaining]
    }
}

impl Machine {
    pub fn new(image: &Image, backend: Backend) -> Result<Self, String> {
        let mut plan = Plan::new(false, &[]);
        if image.supervisor {
            let v = crate::whp::vectors();
            plan = plan.with_services(Services {
                dispatch: v.rv64_dispatch,
                handler: v.rv64_fault,
                refill: v.rv64_refill,
                trap: v.rv64_trap,
                instruction: v.rv64_system,
            });
        }
        let mut vm = FlatVm::sv39(backend, &plan)?;
        vm.ram()
            .copy_from_slice(object::pod::bytes_of_slice(&image.ram));
        vm.prepare(image.entry, BLOCK_LIMIT)?;
        let mut m = Self {
            vm,
            plan,
            backend,
            rvc: image.rvc,
            translations: 0,
            returns: 0,
        };
        if !image.supervisor {
            m.ctx().x[2] = SP;
            m.ctx().sys = System::fixed();
        }
        m.ctx().rvc = u32::from(image.rvc);
        m.ctx().shadow_pages = 1; // PDPT at the start of the shadow pool
        Ok(m)
    }

    pub fn ctx(&mut self) -> &mut Context {
        // SAFETY: Context is an integer-only repr(C) with an Execution
        // prefix. The stopped VP's private state page fits it and is aligned.
        unsafe { &mut *self.vm.context_page().as_mut_ptr().cast() }
    }

    // The benchmark primes known loop entries while the VP is stopped.
    // Perform the same checked fetch that supplies a supervisor miss.
    pub(super) fn prime(&mut self, pc: u64) -> Result<(), String> {
        let sys = self.ctx().sys;
        // SAFETY: RAM consists of whole page-aligned frames.
        let (_, frames, _) = unsafe { self.vm.ram().align_to_mut::<u64>() };
        self.ctx().fetch = sv39::fetch(frames, &sys, pc, self.rvc)
            .map_err(|e| format!("cannot prime {pc:#x}: {e:?}"))?;
        self.translate(pc, BLOCK_WORDS).map(|_| ())
    }

    fn translate(&mut self, pc: u64, limit: usize) -> Result<Option<Stop>, String> {
        let sys = self.ctx().sys;
        let fetch = if self.plan.managed() {
            self.ctx().fetch
        } else {
            // SAFETY: the VM reserves a page-aligned, whole number of pages.
            let (_, frames, _) = unsafe { self.vm.ram().align_to_mut::<u64>() };
            match sv39::fetch(frames, &sys, pc, self.rvc) {
                Ok(fetch) => fetch,
                Err((cause, value)) => {
                    self.vm.context().left -= 1;
                    return Ok(Some(Stop::Trap(cause, value)));
                }
            }
        };
        let mut split = [0; 4];
        let bytes = instruction_bytes(self.vm.ram(), fetch, &mut split);
        let code = jit::block(
            bytes,
            pc,
            self.rvc,
            sys.satp == 0,
            limit,
            &self.plan,
            self.backend,
        );
        self.vm.install(pc, &code, 0..0)?;
        self.translations += 1;
        Ok(None)
    }

    pub fn execute(&mut self, limit: usize) -> Result<Stop, String> {
        loop {
            self.returns += 1;
            let port = self.vm.run()?;
            let ctx = self.ctx();
            let pc = ctx.exec.key;
            let stop = match port {
                TRANSLATE => {
                    let Some(stop) = self.translate(pc, limit)? else {
                        continue;
                    };
                    stop
                }
                RESULT if ctx.x[17] == u64::from(RESULT_CALL) => Stop::Result(ctx.x[10]),
                RESULT => Stop::Trap(9, 0),
                TRAP => Stop::Trap(ctx.exec.fault_kind, ctx.fault_value),
                BUDGET => Stop::Budget,
                _ => return Err(format!("unexpected RV64 exit {port:#x} at PC {pc:#018x}")),
            };
            // Unhandled traps are terminal for both runners.
            if matches!(stop, Stop::Trap(..)) {
                self.ctx().reservation = 0;
            }
            return Ok(stop);
        }
    }
}

pub fn run(bytes: &[u8], backends: &[Backend], supervisor: bool) -> Result<(), String> {
    let image = if supervisor {
        Image::load_supervisor(bytes)?
    } else {
        Image::load(bytes)?
    };
    let mut first = None;
    for &backend in backends {
        let mut m = Machine::new(&image, backend)?;
        let stop = m.execute(BLOCK_WORDS)?;
        let ctx = m.ctx();
        let pc = ctx.exec.key;
        let blocks = BLOCK_LIMIT - ctx.exec.left;
        let state = (stop, pc, ctx.x, ctx.reservation, ctx.f, ctx.fcsr, ctx.sys);
        let ram = m.vm.ram();
        if let Some((expected, ref previous)) = first {
            if state != expected {
                return Err(format!(
                    "{}: RV64 state mismatch at PC {pc:#018x}",
                    backend.name()
                ));
            }
            if let Some(i) = ram.iter().zip(previous).position(|(a, b)| a != b) {
                return Err(format!(
                    "{}: RV64 RAM mismatch at PA {i:#x}",
                    backend.name()
                ));
            }
        } else {
            first = Some((state, ram.to_vec()));
        }
        let result = match stop {
            Stop::Result(value) => format!("result = {value:#018x}"),
            Stop::Trap(cause, value) => {
                format!("trap at PC {pc:#018x}, scause={cause}, stval={value:#018x}")
            }
            Stop::Budget => format!("guest block limit reached at PC {pc:#018x}"),
        };
        println!("{:7} {result}", backend.name());
        println!(
            "        {blocks} blocks executed, {} translated ({} bytes), {} cache flushes, {} WHP returns",
            m.translations, m.vm.code_bytes, m.vm.cache.flushes, m.returns
        );
    }
    if !matches!(first, Some(((Stop::Result(_), ..), _))) {
        return Err("RV64 guest stopped without a result".into());
    }
    Ok(())
}
