//! One RV64 SBI boot. The caller decides when to stop or start a new boot.
use super::*;
use crate::rv64::program::Machine;

pub(crate) struct Board {
    pub machine: Machine,
    pub console: Console,
}

impl Board {
    pub fn reset(boot: &Boot, backend: Backend) -> Result<Self, String> {
        let mut machine = Machine::start(boot.entry, boot.rvc, true, boot.sys, backend)?;
        machine.ctx().x = boot.x;
        boot.install(machine.vm.ram());
        Ok(Self {
            machine,
            console: Console::default(),
        })
    }

    pub fn service(&mut self) -> Option<Event> {
        let m = &mut self.machine;
        let mut args = m.ctx().x[10..18].try_into().unwrap();
        let event = call(&mut args, m.vm.ram(), &mut self.console);
        let ctx = m.ctx();
        ctx.x[10..12].copy_from_slice(&args[..2]);
        if let Some(Event::TimerSet(deadline)) = event {
            ctx.sys.deadline = deadline;
        }
        event
    }

    pub fn next_event(&mut self) -> Result<Event, String> {
        loop {
            match self.machine.execute(BLOCK_WORDS)? {
                Stop::Sbi => {
                    let event = self.service();
                    if let Some(reset @ (Event::Shutdown | Event::Reboot | Event::SystemFailure)) =
                        event
                    {
                        return Ok(reset);
                    }
                    self.machine.vm.resume()?;
                    if let Some(event) = event {
                        return Ok(event);
                    }
                }
                Stop::Budget => return Ok(Event::Budget),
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
