//! Bounded, noninteractive execution of a supervisor ELF on the SBI board.
use super::{Boot, Event, system::System};
use crate::{abi::*, machine::compare_state};
use std::io::{self, Write};

fn execute(system: &mut System, output: &mut impl Write) -> Result<Event, String> {
    loop {
        match system.next_event()? {
            Event::Console => output
                .write_all(&system.console.output)
                .map_err(|e| e.to_string())?,
            Event::TimerSet(_) | Event::TimerEnabled => {}
            reset @ (Event::Shutdown | Event::Reboot) => return Ok(reset),
            Event::SystemFailure => return Err("SBI reset due to system failure".into()),
            Event::Budget => return Err("guest block limit reached".into()),
        }
    }
}

// Retain just one reference boot when comparing backends.
struct Snapshot {
    cpu: Cpu,
    ram: Vec<u32>,
    serial: Vec<u8>,
    reset: Event,
}

impl Snapshot {
    fn compare(&self, system: &mut System, serial: &[u8], reset: &Event) -> Result<(), String> {
        if self.reset != *reset || self.serial != serial {
            return Err("reset request or console output differs".into());
        }
        let cpu = *system.vm.cpu();
        if self.cpu.idle_ticks != cpu.idle_ticks
            || self.cpu.timer_interrupts != cpu.timer_interrupts
            || self.cpu.sv32_fetch != cpu.sv32_fetch
        {
            return Err("idle ticks, timer interrupts or Sv32 fetches differ".into());
        }
        compare_state(&self.cpu, &self.ram, &cpu, system.vm.ram())
    }
}

pub fn run(bytes: &[u8], backends: &[Backend]) -> Result<(), String> {
    let image = Boot::supervisor(bytes)?;
    let mut first: Option<Snapshot> = None;
    for &backend in backends {
        let name = backend.name();
        let mut system = System::reset(&image, backend, CacheMode::Reuse, None)?;
        let mut serial = Vec::new();
        let result = execute(&mut system, &mut serial);
        io::stdout().write_all(&serial).map_err(|e| e.to_string())?;
        let reset = result.map_err(|e| format!("{name}: {e}"))?;
        let cpu = *system.vm.cpu();
        if let Some(reference) = &first {
            reference
                .compare(&mut system, &serial, &reset)
                .map_err(|e| format!("{name}: {e}"))?;
        }
        println!(
            "{name:7} {reset:?} requested at PC {:#010x}, sv32_fetch={} ticks={} idle_ticks={} timer_interrupts={}",
            cpu.pc,
            cpu.sv32_fetch != 0,
            cpu.time,
            cpu.idle_ticks,
            cpu.timer_interrupts
        );
        println!(
            "        {} blocks executed, {}",
            BLOCK_LIMIT - cpu.blocks_left,
            system.vm.counters()
        );
        if first.is_none() && backends.len() > 1 {
            first = Some(Snapshot {
                cpu,
                ram: system.vm.ram().to_vec(),
                serial,
                reset,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::WHP;

    #[test]
    #[ignore = "requires an active WHP hypervisor"]
    fn non_linux_supervisor_reboots_on_a_fresh_board() {
        let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
        let image = Boot::supervisor(include_bytes!("../../tests/fixtures/rv32-sbi.elf")).unwrap();
        let mut first: Option<Snapshot> = None;
        for backend in [Backend::Shadow, Backend::Tlb256] {
            for boot in 1..=2 {
                let mut system = System::reset(&image, backend, CacheMode::Reuse, None).unwrap();
                assert_eq!(system.vm.cpu().guest_state(), image.cpu.guest_state());
                assert_eq!(system.vm.translations, 0);
                assert_eq!(system.vm.cpu().reuse.probes, 0);
                assert_eq!(system.vm.ram()[0], 0);
                assert!(system.console.input.is_empty());
                assert_eq!(system.counts(), Default::default());
                let mut serial = Vec::new();
                let reset = execute(&mut system, &mut serial).unwrap();
                let cpu = *system.vm.cpu();
                assert_eq!(reset, Event::Reboot, "{backend:?} boot {boot}");
                assert_eq!(&cpu.x[10..12], &[1, 0]); // cold reboot, no failure
                assert_eq!(serial, b"Sv32 active\nTimer handled\n");
                assert_ne!(cpu.satp & crate::sv32::MODE, 0);
                assert_eq!(cpu.sv32_fetch, 1);
                assert_eq!((cpu.timer_interrupts, cpu.scause), (1, 0x8000_0005));
                assert_eq!((cpu.deadline, cpu.sip()), (u64::MAX, 0));
                assert!(cpu.idle_ticks > 0);
                assert_eq!(
                    cpu.time - cpu.idle_ticks,
                    u64::from(BLOCK_LIMIT - cpu.blocks_left)
                );
                if let Some(reference) = &first {
                    reference.compare(&mut system, &serial, &reset).unwrap();
                } else {
                    first = Some(Snapshot {
                        cpu,
                        ram: system.vm.ram().to_vec(),
                        serial,
                        reset,
                    });
                }
                // Leave state outside the image and pending input for the next reset.
                system.vm.ram()[0] = 0xdead_beef;
                system.console.enqueue(b"stale").unwrap();
            }
        }
    }

    #[test]
    #[ignore = "requires an active WHP hypervisor"]
    fn shutdown_failure_trap_and_budget_require_no_console_markers() {
        let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
        for (word, reason, expected) in [
            (0x73u32, 0, Ok(Event::Shutdown)),
            (0x73, 1, Err("system failure")),
            (0x0010_0073, 0, Err("unhandled exception")),
            (0x6f, 0, Err("block limit")),
        ] {
            let code = word.to_le_bytes();
            let mut image = Boot::new(
                Rv32Config::sbi(RAM_SIZE as u32, false),
                0,
                vec![(0, &code)],
                None,
                0,
            )
            .unwrap();
            image.cpu.x[17] = super::super::sbi::SRST;
            image.cpu.x[11] = reason;
            let mut system =
                System::reset(&image, Backend::Shadow, CacheMode::Reuse, None).unwrap();
            let result = execute(&mut system, &mut io::sink());
            match expected {
                Ok(event) => assert_eq!(result.unwrap(), event),
                Err(message) => assert!(result.unwrap_err().contains(message)),
            }
            if word == 0x6f {
                assert_eq!(system.vm.cpu().time, u64::from(BLOCK_LIMIT));
            }
        }
    }
}
