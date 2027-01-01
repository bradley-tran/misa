use super::*;
use crate::{
    execution::{FlatVm, Plan},
    sv39::{Access, Context},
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
fn fetch<'a>(
    ram: &'a mut [u64],
    pc: u64,
    rvc: bool,
    split: &'a mut [u8; 4],
) -> Result<&'a [u8], Stop> {
    let at = sv39::walk(ram, pc, Access::Fetch)
        .map_err(|cause| Stop::Trap(cause, pc))?
        .pa;
    let remaining = PAGE - at % PAGE;
    if rvc && remaining == 2 && object::pod::bytes_of_slice(ram)[at] & 3 == 3 {
        split[..2].copy_from_slice(&object::pod::bytes_of_slice(ram)[at..at + 2]);
        let next = pc.wrapping_add(2);
        let second =
            sv39::walk(ram, next, Access::Fetch).map_err(|cause| Stop::Trap(cause, next))?;
        split[2..].copy_from_slice(&object::pod::bytes_of_slice(ram)[second.pa..second.pa + 2]);
        Ok(split)
    } else {
        Ok(&object::pod::bytes_of_slice(ram)[at..at + remaining])
    }
}

impl Machine {
    pub fn new(image: &Image, backend: Backend) -> Result<Self, String> {
        let plan = Plan::new(false, &[]);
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
        m.ctx().x[2] = SP;
        m.ctx().shadow_pages = 1; // PDPT at the start of the shadow pool
        Ok(m)
    }

    pub fn ctx(&mut self) -> &mut Context {
        // SAFETY: Context is an integer-only repr(C) with an Execution
        // prefix. The stopped VP's private state page fits it and is aligned.
        unsafe { &mut *self.vm.context_page().as_mut_ptr().cast() }
    }

    fn translate(&mut self, pc: u64, limit: usize) -> Result<Option<Stop>, String> {
        let ram = self.vm.ram();
        // SAFETY: the VM reserves a page-aligned, whole number of pages.
        let (_, frames, _) = unsafe { ram.align_to_mut::<u64>() };
        let mut split = [0; 4];
        let bytes = match fetch(frames, pc, self.rvc, &mut split) {
            Ok(bytes) => bytes,
            Err(stop) => {
                self.vm.context().left -= 1;
                return Ok(Some(stop));
            }
        };
        let code = jit::block(bytes, pc, self.rvc, limit, &self.plan, self.backend);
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
                TRAP => Stop::Trap(ctx.exec.fault_kind, ctx.stval),
                BUDGET => Stop::Budget,
                _ => return Err(format!("unexpected RV64 exit {port:#x} at PC {pc:#018x}")),
            };
            // Fetch faults, runtime faults and JIT traps all terminate here.
            if matches!(stop, Stop::Trap(..)) {
                self.ctx().reservation = 0;
            }
            return Ok(stop);
        }
    }
}

pub fn run(bytes: &[u8], backends: &[Backend]) -> Result<(), String> {
    let image = Image::load(bytes)?;
    let mut first = None;
    for &backend in backends {
        let mut m = Machine::new(&image, backend)?;
        let stop = m.execute(BLOCK_WORDS)?;
        let ctx = m.ctx();
        let pc = ctx.exec.key;
        let blocks = BLOCK_LIMIT - ctx.exec.left;
        let state = (stop, pc, ctx.x, ctx.reservation, ctx.f, ctx.fcsr);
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
