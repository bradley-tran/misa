//! One RV64 SBI boot. The caller decides when to stop or start a new boot.
use super::*;
use crate::rv64::program::Machine;

pub(crate) struct Board {
    pub machine: Machine,
    pub console: Console,
    pub devices: devices::Devices,
}

impl Board {
    pub fn reset(boot: &Boot, backend: Backend) -> Result<Self, String> {
        let mut machine = Machine::start(boot.entry, boot.rvc, true, boot.sys, backend)?;
        machine.ctx().x = boot.x;
        boot.install(machine.vm.ram());
        Ok(Self {
            machine,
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

    // None denotes the requested stop after the timer handler returns.
    pub fn next_event(&mut self) -> Result<Option<Event>, String> {
        loop {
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
                    self.devices
                        .complete(self.machine.ctx(), &mut self.console.output);
                    self.machine.vm.resume()?;
                    if !self.console.output.is_empty() {
                        return Ok(Some(Event::Console));
                    }
                }
                Stop::TimerHandled => return Ok(None),
                Stop::Budget => return Ok(Some(Event::Budget)),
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
