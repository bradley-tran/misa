//! One boot of the SBI board. Session policy lives outside this module.
use super::{Boot, Event, plic::Devices, sbi};
use crate::{
    abi::*,
    devices::{Console, Counts},
    machine::Machine,
};
use std::fs::File;

pub struct System<'a> {
    pub vm: Machine,
    pub console: Console,
    pub disk: Option<&'a mut File>,
    pub(crate) devices: Devices,
}

impl<'a> System<'a> {
    /// Reset always allocates a new partition, including RAM and both caches.
    /// A disk belongs to the caller and can remain open across resets.
    pub fn reset(
        image: &Boot,
        backend: Backend,
        cache: CacheMode,
        disk: Option<&'a mut File>,
    ) -> Result<Self, String> {
        if image.cpu.config.has_disk() != disk.is_some() {
            return Err("disk attachment disagrees with RV32 machine configuration".into());
        }
        let vm = Machine::sbi(backend, image.cpu, cache, |ram| image.install(ram))?;
        Ok(Self {
            vm,
            console: Console::default(),
            disk,
            devices: Devices::default(),
        })
    }

    pub fn counts(&self) -> Counts {
        self.devices.counts
    }

    /// Only the dispatcher charges ticks. Handle each resumable exit once
    /// and leave the stopped VP ready for the next call.
    pub fn next_event(&mut self) -> Result<Event, String> {
        let vm = &mut self.vm;
        loop {
            let event = match vm.enter()? {
                TRANSLATE => {
                    vm.translation_miss(false)?;
                    continue;
                }
                MMIO => {
                    let mut cpu = *vm.cpu();
                    let (ram, writes) = vm.partition_mut().ram_io();
                    self.devices.complete(
                        &mut cpu,
                        ram,
                        writes,
                        self.disk.as_deref_mut().ok_or("MMIO without disk")?,
                    )?;
                    *vm.cpu() = cpu;
                    None
                }
                SBI => {
                    let mut cpu = *vm.cpu();
                    let (ram, writes) = vm.partition_mut().ram_io();
                    let action = sbi::call_tracking(&mut cpu, ram, &mut self.console, |range| {
                        writes.ram.mark(range)
                    });
                    *vm.cpu() = cpu;
                    if let Some(reset @ (Event::Shutdown | Event::Reboot | Event::SystemFailure)) =
                        action
                    {
                        return Ok(reset);
                    }
                    action
                }
                TIMER_ENABLED => Some(Event::TimerEnabled),
                BUDGET => Some(Event::Budget),
                TRAP => {
                    let c = vm.cpu();
                    return Err(format!(
                        "unhandled exception at PC {:#010x}, scause={}, stval={:#010x}",
                        c.sepc, c.scause, c.stval
                    ));
                }
                port => return Err(format!("unexpected SBI machine exit {port:#x}")),
            };
            vm.redispatch()?;
            if let Some(event) = event {
                return Ok(event);
            }
        }
    }
}
