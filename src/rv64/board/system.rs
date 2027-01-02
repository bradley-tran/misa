//! One RV64 SBI boot. The caller decides when to stop or start a new boot.
use super::*;
use crate::rv64::program::{Cache, Machine};

pub(crate) struct Board {
    pub machine: Machine,
    pub disk: Option<std::fs::File>,
    pub console: Console,
    pub devices: devices::Devices,
}

impl Board {
    pub fn reset(boot: &Boot, backend: Backend) -> Result<Self, String> {
        Self::with_disk(boot, backend, None, Cache::Classic)
    }

    pub fn with_disk(
        boot: &Boot,
        backend: Backend,
        disk: Option<std::fs::File>,
        cache: Cache,
    ) -> Result<Self, String> {
        if (boot.sys.config.disk != 0) != disk.is_some() {
            return Err("RV64 disk attachment disagrees with device tree".into());
        }
        let mut machine = Machine::start(boot.entry, boot.rvc, true, boot.sys, backend, cache)?;
        machine.ctx().x = boot.x;
        boot.install(machine.vm.ram());
        Ok(Self {
            machine,
            disk,
            console: Console::default(),
            devices: devices::Devices::default(),
        })
    }

    pub fn service(&mut self) -> Option<Event> {
        let m = &mut self.machine;
        let mut args: [u64; 8] = m.ctx().x[10..18].try_into().unwrap();
        let ipi = args[7] == sv39::IPI
            && args[6] == 0
            && sv39::hart_selected(args[0], args[1]) == Some(true);
        let event = call(&mut args, m.vm.ram(), &mut self.console);
        let ctx = m.ctx();
        ctx.x[10..12].copy_from_slice(&args[..2]);
        if let Some(Event::TimerSet(deadline)) = event {
            ctx.sys.deadline = deadline;
            // A later TIME call can replace or cancel the earlier rearm.
            if ctx.timer.depth != 0 {
                ctx.timer.rearmed = 0;
            }
            if ctx.timer.depth == 1 && (deadline > ctx.sys.time || deadline == u64::MAX) {
                ctx.timer.caller = ctx.x[1];
                ctx.timer.at = ctx.sys.time;
                ctx.timer.rearmed = deadline;
            }
        }
        if ipi {
            ctx.sys.pending |= sv39::SSIP;
        }
        event
    }

    pub(in crate::rv64) fn complete_mmio(&mut self) -> Result<(), String> {
        let ctx = self.machine.ctx();
        let pa = u64::from(ctx.mmio_pa);
        let value = if pa >= sv39::BLOCK_BASE {
            let t = ctx.transfer;
            let write = (t.store != 0).then_some(ctx.x[t.reg as usize] as u32);
            let (ram, writes) = self.machine.vm.partition_mut().ram_io();
            self.devices.counts.mmio += 1;
            Some(self.devices.block.access(
                (pa - sv39::BLOCK_BASE) as u32,
                write,
                (CONFIG.base, ram),
                self.disk.as_mut().ok_or("virtio MMIO without RV64 disk")?,
                &mut self.devices.counts,
                writes,
            )?)
        } else {
            None
        };
        self.devices
            .complete(self.machine.ctx(), &mut self.console.output, value);
        Ok(())
    }

    // None denotes the requested stop after the timer handler returns.
    pub fn next_event(&mut self) -> Result<Option<Event>, String> {
        loop {
            if !self.console.input.is_empty() {
                self.devices.feed(self.machine.ctx(), &mut self.console);
            }
            match self.machine.execute(BLOCK_WORDS)? {
                Stop::Sbi => {
                    let event = self.service();
                    if let Some(reset @ (Event::Shutdown | Event::Reboot | Event::SystemFailure)) =
                        event
                    {
                        return Ok(Some(reset));
                    }
                    self.machine.vm.resume()?;
                    if let Some(event) = event {
                        return Ok(Some(event));
                    }
                }
                Stop::Mmio => {
                    self.complete_mmio()?;
                    self.machine.vm.resume()?;
                    if !self.console.output.is_empty() {
                        return Ok(Some(Event::Console));
                    }
                }
                Stop::TimerHandled => return Ok(None),
                Stop::Budget => {
                    self.machine.vm.resume()?;
                    return Ok(Some(Event::Budget));
                }
                Stop::Trap(cause, value) => {
                    return Err(format!(
                        "unhandled exception at PC {:#018x}, scause={cause:#018x}, stval={value:#018x}",
                        self.machine.ctx().exec.key
                    ));
                }
                Stop::Result(_) => {
                    return Err("unexpected private result call on SBI machine".into());
                }
            }
        }
    }
}
