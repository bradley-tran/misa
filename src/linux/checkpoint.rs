//! Checkpoints belong to the emulated machine. WHP registers, addresses,
//! translation caches and the stopped x64 stack never leave their partition.
use super::{
    Comparison, Options, boot, disk,
    session::{Session, Stage},
};
use crate::{
    abi::*,
    arm::linux_guest,
    arm_system::{self, board::Board},
    devices::{Block, Console, Counts, DISK_BYTES},
    rv32::plic::Devices,
    whp::Vm,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::Path,
};
mod file;
mod measure;
#[cfg(test)]
mod tests;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target {
    #[default]
    Normal,
    Shell(bool),
    Prompt,
    Written,
    End,
}

impl Target {
    pub fn stop(self, session: &Session) -> bool {
        match self {
            Self::Prompt => session.stage == Stage::Workload && session.benchmark_step == 0,
            Self::Written => session.stage == Stage::Reboot,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Debug)]
pub(crate) struct Config {
    pub arm: bool,
    pub backend: Backend,
    pub mib: u32,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) enum MachineState {
    Rv32 {
        cpu: Cpu,
        devices: Devices,
        seen: [bool; 4],
        tail: Vec<u8>,
        stopped: bool,
        enabled: bool,
    },
    Arm {
        key: u64,
        left: u32,
        cpu: arm_system::State,
        sys: arm_system::System,
        board: Box<Board>,
        block: Block,
        counts: Counts,
        serial: Vec<u8>,
        banner: bool,
        clocksource: bool,
    },
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct State {
    pub machine: MachineState,
    pub session: Session,
    pub console: Console,
}

impl State {
    pub fn new(machine: MachineState, session: &Session, console: &Console) -> Self {
        // Output has already been consumed by both the parser and serial log.
        Self {
            machine,
            session: session.clone(),
            console: Console {
                input: console.input.clone(),
                output: Vec::new(),
            },
        }
    }

    fn validate(&self, cfg: Config, kernel: &[u8]) -> Result<(), String> {
        if !self.session.valid_checkpoint()
            || !self.console.output.is_empty()
            || self.console.input.len() > 4096
            || !Backend::ALL.contains(&cfg.backend)
        {
            return Err("invalid checkpoint session or backend".into());
        }
        let valid = match &self.machine {
            MachineState::Rv32 {
                cpu, devices, tail, ..
            } if !cfg.arm => {
                let image = super::load(kernel, cfg.mib, true)?;
                cpu.config == image.cpu.config
                    && cpu.x[0] == 0
                    && cpu.user <= 1
                    && cpu.vector_set <= 1
                    && cpu.host_event == 0
                    && cpu.blocks_left <= BLOCK_LIMIT
                    && cpu.idle_ticks <= cpu.time
                    && matches!(cpu.external_pending, 0 | SEIE)
                    && (cpu.reservation == 0
                        || (cpu.reservation % 4 == 1
                            && cpu.reservation as usize <= cpu.ram_bytes()))
                    && tail.len() <= 64
                    && devices.valid(cpu.ram_bytes())
            }
            MachineState::Arm {
                key,
                left,
                cpu,
                sys,
                board,
                block,
                serial,
                ..
            } if cfg.arm => {
                linux_guest::validate(kernel)?;
                cfg.mib == 128
                    && matches!(cfg.backend, Backend::Shadow | Backend::Tlb256)
                    && *key <= u32::MAX as u64
                    && *key & 3 != 2
                    && *left <= BLOCK_LIMIT
                    && [cpu.n, cpu.z, cpu.c, cpu.v, cpu.q].iter().all(|&v| v <= 1)
                    && matches!(
                        sys.mode(),
                        arm_system::USR
                            | arm_system::FIQ
                            | arm_system::IRQ
                            | arm_system::SVC
                            | arm_system::ABT
                            | arm_system::UND
                            | arm_system::SYS
                    )
                    && board.valid_checkpoint()
                    && serial.len() <= 64
                    && block.valid(128 << 20)
            }
            _ => false,
        };
        if !valid {
            return Err("invalid checkpoint CPU, board or device state".into());
        }
        Ok(())
    }
}

pub(crate) enum Stop {
    Paused,
    Reboot,
    Shutdown,
}

// Each adapter owns one partition and borrows its private disk across boots.
pub(crate) trait Guest {
    fn parts(&mut self) -> (&mut Vm, &mut File);
    fn state(&mut self) -> State;
    fn restore(&mut self, state: &State);
    fn drive(&mut self, target: Target, log: &mut File) -> Result<Stop, String>;
}

fn create<'d>(
    cfg: Config,
    kernel: &[u8],
    disk: &'d mut File,
    second: bool,
) -> Result<Box<dyn Guest + 'd>, String> {
    let session = Session::checkpoint(cfg.arm, second);
    if cfg.arm {
        linux_guest::checkpoint_guest(cfg.backend, kernel, disk, session)
    } else {
        boot::checkpoint_guest(
            cfg.backend,
            &super::load(kernel, cfg.mib, true)?,
            disk,
            session,
        )
    }
}

struct Full {
    state: State,
    ram: Vec<u8>,
    disk: Vec<u8>,
}

impl Full {
    fn capture(guest: &mut dyn Guest) -> Result<Self, String> {
        let state = guest.state();
        let (vm, disk) = guest.parts();
        Ok(Self {
            state,
            ram: vm.memory()[RAM..].to_vec(),
            disk: disk::snapshot(disk)?,
        })
    }

    fn restore<'a>(
        &self,
        cfg: Config,
        kernel: &[u8],
        disk: &'a mut File,
    ) -> Result<Box<dyn Guest + 'a>, String> {
        disk.write_all(&self.disk).map_err(err)?;
        disk::validate_disk(disk, false).map_err(err)?;
        let mut guest = create(cfg, kernel, disk, false)?;
        guest.parts().0.memory()[RAM..].copy_from_slice(&self.ram);
        guest.restore(&self.state);
        Ok(guest)
    }
}

fn err(e: io::Error) -> String {
    e.to_string()
}

pub(super) fn run(options: Options<'_>) -> Result<(), String> {
    let path = Path::new(options.path);
    let dest = options.save.map(Path::new);
    if let Some(p) = dest {
        file::check_destination(p)?;
    }
    let (cfg, kernel, mut saved) = if options.resume {
        let (cfg, kernel, full) = file::read(path)?;
        if !matches!(
            full.state.session.stage,
            Stage::Boot | Stage::Prompt | Stage::Interactive
        ) {
            return Err("checkpoint is not an interactive shell".into());
        }
        (cfg, kernel, Some(full))
    } else {
        let kernel = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let cfg = Config {
            arm: options.arm,
            backend: options.backends[0],
            mib: options.mib,
        };
        if cfg.arm {
            linux_guest::validate(&kernel)?;
        } else {
            super::load(&kernel, cfg.mib, true)?;
        }
        if options.comparison == Some(Comparison::Checkpoint) {
            return measure::run(
                cfg.arm,
                &kernel,
                &path.with_file_name(if cfg.arm {
                    "benchmark.ext2"
                } else {
                    "rootfs.ext2"
                }),
                options.quick,
            );
        }
        (cfg, kernel, None)
    };
    let mut disk = if saved.is_some() {
        disk::private().map_err(err)?
    } else {
        let live = Path::new(if cfg.arm {
            ".misa/arm/rootfs.ext2"
        } else {
            ".misa/rootfs.ext2"
        });
        disk::copy_source(live, &path.with_file_name("rootfs.ext2"))?
    };
    let dir = Path::new("target/misa-linux/checkpoints");
    fs::create_dir_all(dir).map_err(err)?;
    let mut log = File::create_new(dir.join(format!(
            "{}-{}.log",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        )))
    .map_err(err)?;
    eprintln!(
        "{} {} ({} MiB), private disk. Unsaved changes disappear at exit.",
        if cfg.arm { "ARM" } else { "RV32" },
        cfg.backend.name(),
        cfg.mib
    );
    if let Some(p) = dest {
        eprintln!("F12 saves to {} and exits.", p.display());
    }
    if saved.is_some() {
        eprintln!("Resuming at the saved PC. Press Enter for a fresh prompt if idle.");
    }
    loop {
        let mut guest = match saved.take() {
            Some(full) => full.restore(cfg, &kernel, &mut disk)?,
            None => create(cfg, &kernel, &mut disk, false)?,
        };
        loop {
            match guest.drive(Target::Shell(dest.is_some()), &mut log)? {
                Stop::Reboot => break,
                Stop::Shutdown => return Ok(()),
                Stop::Paused => {}
            }
            let Some(p) = dest else {
                return Err("unexpected shell stop".into());
            };
            match Full::capture(&mut *guest).and_then(|full| file::write(p, cfg, &kernel, &full)) {
                Ok(()) => {
                    eprintln!("Saved {}", p.display());
                    return Ok(());
                }
                Err(e) => eprintln!(
                    "Could not save checkpoint: {e}. Correct the error and press F12 to retry."
                ),
            }
        }
    }
}
