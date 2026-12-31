//! ARM ELF execution with fixed mappings or a guest-controlled MMU.
use super::*;
use crate::arm_system::shadow::{self, Policy};
use crate::elf::{ARM_SP, ArmImage};
use std::fmt;

pub(crate) mod linux;
pub use linux::run as run_linux;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stop {
    Result(u32),
    Fetch,
    Read(u32),
    Write(u32),
    Alignment(u32),
    Target(u32),
    Instruction(u32),
    Svc(u32),
    Budget,
}

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Result(value) => write!(f, "result = {value:#010x}"),
            Self::Fetch => write!(f, "instruction fetch denied"),
            Self::Read(addr) => write!(f, "read denied at {addr:#010x}"),
            Self::Write(addr) => write!(f, "write denied at {addr:#010x}"),
            Self::Alignment(addr) => write!(f, "unaligned access at {addr:#010x}"),
            Self::Target(addr) => write!(f, "invalid ARM-state target {addr:#010x}"),
            Self::Instruction(word) => write!(f, "unsupported instruction {word:#010x}"),
            Self::Svc(imm) => write!(f, "unexpected SVC #{imm:#x}"),
            Self::Budget => write!(f, "guest block limit reached"),
        }
    }
}

pub(super) struct Machine<'a> {
    pub(super) vm: FlatVm,
    image: Option<&'a ArmImage>,
    backend: Backend,
    plan: Plan,
    pub(super) translations: usize,
    pub(super) returns: usize,
}

impl<'a> Machine<'a> {
    fn services(plan: Plan, linux: Option<CacheMode>) -> Plan {
        let v = crate::whp::vectors();
        plan.with_services(crate::execution::Services {
            dispatch: match linux {
                Some(CacheMode::Reuse) => v.arm_reuse_dispatch,
                Some(CacheMode::ArmDisk) => v.arm_disk_dispatch,
                Some(CacheMode::Classic) => v.arm_linux_dispatch,
                None => v.arm_dispatch,
            },
            handler: v.arm_fault,
            refill: v.arm_refill,
            trap: v.arm_trap,
            instruction: v.arm_instruction,
        })
    }

    fn supervisor(image: &'a ArmImage, backend: Backend, plan: Plan) -> Result<Self, String> {
        Self::supervisor_with(image, backend, plan, shadow::DEFAULT)
    }

    fn supervisor_with(
        image: &'a ArmImage,
        backend: Backend,
        plan: Plan,
        paging: Policy,
    ) -> Result<Self, String> {
        let mut m = Self::new(image, backend, Self::services(plan, None))?;
        m.paging(paging);
        Ok(m)
    }

    fn paging(&mut self, policy: Policy) {
        if self.backend == Backend::Shadow {
            context(&mut self.vm).paging = policy;
            if policy != Policy::Single {
                shadow::initialize(self.vm.partition_mut().memory());
            } else {
                context(&mut self.vm).mapping.peak_tables = SHADOW_TABLES as u64;
            }
        }
    }

    pub(super) fn new(image: &'a ArmImage, backend: Backend, plan: Plan) -> Result<Self, String> {
        let mut vm = if plan.managed() {
            let mut vm = FlatVm::new(backend, &plan, &[])?;
            context(&mut vm).sys = System::initial();
            vm
        } else {
            let mut vm = FlatVm::mapped(backend, &plan, &image.permissions)?;
            state(&mut vm).r[13] = ARM_SP;
            vm
        };
        vm.ram().copy_from_slice(&image.ram);
        vm.prepare(image.entry.into(), BLOCK_LIMIT)?;
        Ok(Self {
            vm,
            image: Some(image),
            backend,
            plan,
            translations: 0,
            returns: 0,
        })
    }

    fn translate(&mut self, key: u32, limit: usize) -> Result<bool, String> {
        let pc = key & !1;
        // The partition has checked supervisor fetch permissions for this
        // 1 KiB subpage and resolved any split Thumb call separately.
        let (ram, at, span, suffix, fsr) = if self.plan.managed() {
            let ctx = context(&mut self.vm);
            let (at, suffix, fsr) = (
                ctx.fetch_pa as usize,
                ctx.suffix_pa as usize,
                ctx.suffix_fsr,
            );
            (&*self.vm.ram(), at, 1024, Some(suffix), fsr)
        } else {
            let at = pc as usize;
            let image = self.image.expect("fixed mapping requires ELF");
            if at >= RAM_SIZE || key & 3 == 2 || image.permissions[at / PAGE] & FLAT_X == 0 {
                return Ok(false);
            }
            let next = at / PAGE + 1;
            let suffix = image
                .permissions
                .get(next)
                .filter(|&&p| p & FLAT_X != 0)
                .map(|_| next * PAGE);
            (image.ram.as_slice(), at, PAGE, suffix, 0)
        };
        let remaining = span - at % span;
        let (code, bytes) = if key & 1 != 0 {
            let n = limit.min(remaining / 2);
            let end = at + n * 2;
            let mut halves = [[0; 2]; BLOCK_WORDS + 1];
            halves[..n].copy_from_slice(ram[at..end].as_chunks::<2>().0);
            let extra = if 2 * n < remaining {
                Some(end)
            } else {
                suffix.filter(|_| fsr == 0)
            };
            let count = if let Some(pos) = extra.filter(|_| halves[n - 1][1] >> 3 == 0b11110) {
                halves[n].copy_from_slice(&ram[pos..pos + 2]);
                n + 1
            } else {
                n
            };
            let (code, used) =
                jit::thumb::block(&halves[..count], n, fsr, pc, &self.plan, self.backend);
            (code, used * 2)
        } else {
            let n = limit.min(remaining / 4);
            let mut words = [0; BLOCK_WORDS];
            for (word, chunk) in words.iter_mut().zip(ram[at..at + n * 4].as_chunks::<4>().0) {
                *word = u32::from_le_bytes(*chunk);
            }
            let (code, used) = jit::block(&words[..n], pc, &self.plan, self.backend, false)?;
            (code, used * 4)
        };
        // A call across a 1 KiB boundary may depend on another mapping
        // or on the fault status of its suffix. Keep it local to L1.
        let snapshot = if bytes <= remaining {
            at..at + bytes
        } else {
            0..0
        };
        self.vm.install(key.into(), &code, snapshot)?;
        self.translations += 1;
        Ok(true)
    }

    pub(super) fn execute(&mut self, limit: usize) -> Result<Stop, String> {
        loop {
            self.returns += 1;
            let port = self.vm.run()?;
            let ctx = *self.vm.context();
            let key = ctx.key as u32;
            let pc = key & !1;
            let instruction = || {
                let i = pc as usize;
                let bytes = &self.image.unwrap().ram[i..];
                if key & 1 == 0 {
                    return u32::from_le_bytes(bytes[..4].try_into().unwrap());
                }
                let first = u16::from_le_bytes([bytes[0], bytes[1]]) as u32;
                if first >> 11 == 0b11110 {
                    // Missing suffixes exit via FETCH_FAULT instead.
                    first << 16 | u16::from_le_bytes([bytes[2], bytes[3]]) as u32
                } else {
                    first
                }
            };
            return Ok(match port {
                TRANSLATE => {
                    if self.translate(key, limit)? {
                        continue;
                    }
                    self.vm.context().left -= 1;
                    Stop::Fetch
                }
                RESULT if self.plan.managed() => Stop::Result(state(&mut self.vm).r[0]),
                RESULT => {
                    let imm = instruction() & if key & 1 != 0 { 0xff } else { 0xff_ffff };
                    let r = &state(&mut self.vm).r;
                    if imm == 0 && r[7] == RESULT_CALL {
                        Stop::Result(r[0])
                    } else {
                        Stop::Svc(imm)
                    }
                }
                BUDGET => Stop::Budget,
                TRAP if self.plan.managed() => {
                    return Err(format!("unexpected ARM supervisor trap exit at {pc:#010x}"));
                }
                TRAP => match ctx.fault_kind {
                    READ_FAULT => Stop::Read(ctx.fault_va),
                    WRITE_FAULT => Stop::Write(ctx.fault_va),
                    ALIGN_FAULT => Stop::Alignment(ctx.fault_va),
                    TARGET_FAULT => Stop::Target(ctx.fault_va),
                    INSTRUCTION_FAULT => Stop::Instruction(instruction()),
                    FETCH_FAULT => Stop::Fetch,
                    kind => return Err(format!("unexpected ARM runtime fault {kind}")),
                },
                _ => {
                    return Err(format!(
                        "unexpected ARM runtime exit {port:#x} at {pc:#010x}"
                    ));
                }
            });
        }
    }

    #[cfg(test)]
    fn step(&mut self) -> Result<Option<Stop>, String> {
        self.vm.context().left = 1;
        self.vm.resume()?;
        let stop = self.execute(1)?;
        Ok((stop != Stop::Budget).then_some(stop))
    }
}

fn backends(selection: &[Backend]) -> Result<&[Backend], String> {
    if selection == Backend::ALL {
        Ok(&BACKENDS)
    } else if matches!(selection, [Backend::Shadow | Backend::Tlb256]) {
        Ok(selection)
    } else {
        Err("ARM supports --backend shadow, tlb256 or all".into())
    }
}

pub fn run_elf(bytes: &[u8], selection: &[Backend], supervisor: bool) -> Result<(), String> {
    let backends = backends(selection)?;
    let image = if supervisor {
        ArmImage::load_supervisor(bytes)?
    } else {
        ArmImage::load(bytes)?
    };
    let mut first = None;
    for &backend in backends {
        let plan = Plan::new(false, &[]);
        let mut machine = if supervisor {
            Machine::supervisor(&image, backend, plan)?
        } else {
            Machine::new(&image, backend, plan)?
        };
        let stop = machine.execute(BLOCK_WORDS)?;
        let vm = &mut machine.vm;
        let cpu = (*state(vm), supervisor.then(|| context(vm).sys));
        let ctx = *vm.context();
        let pc = ctx.key & !1;
        let mode = if ctx.key & 1 != 0 { "Thumb" } else { "ARM" };
        if let Some((prev_stop, prev_key, prev_cpu, ref ram)) = first {
            if (stop, ctx.key, cpu) != (prev_stop, prev_key, prev_cpu) {
                return Err(format!(
                    "{}: ARM state mismatch at PC {pc:#010x} ({mode})",
                    backend.name()
                ));
            }
            if let Some(i) = vm.ram().iter().zip(ram).position(|(a, b)| a != b) {
                return Err(format!("{}: ARM RAM mismatch at {i:#010x}", backend.name()));
            }
        } else {
            first = Some((stop, ctx.key, cpu, vm.ram().to_vec()));
        }
        if matches!(stop, Stop::Result(_)) {
            println!("{:7} {stop}", backend.name());
        } else {
            if let Some(sys) = cpu.1 {
                eprintln!(
                    "        mode={:#x} DFSR={:#x} FAR={:#010x} IFSR={:#x}",
                    sys.mode(),
                    sys.cp.dfsr,
                    sys.cp.far,
                    sys.cp.ifsr
                );
            }
            println!(
                "{:7} trap at PC {pc:#010x} ({mode}), {stop}",
                backend.name()
            );
        }
        println!(
            "        {} blocks executed, {} translated ({} bytes), {} cache flushes, {} WHP returns",
            BLOCK_LIMIT - ctx.left,
            machine.translations,
            vm.code_bytes,
            vm.cache.flushes,
            machine.returns
        );
    }
    if !matches!(first, Some((Stop::Result(_), ..))) {
        return Err("ARM guest stopped without a result".into());
    }
    Ok(())
}
