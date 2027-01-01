//! Bounded, noninteractive supervisor command.
use super::{system::Board, *};
use std::io::{self, Write};

pub(in crate::rv64) fn execute(
    board: &mut Board,
    serial: &mut Vec<u8>,
) -> Result<Option<Event>, String> {
    while let Some(event) = board.next_event()? {
        match event {
            Event::Console => {
                // Bound memory even if a guest writes 4 KiB per SBI call
                // throughout the much longer timer run.
                if board.machine.ctx().timer.enabled != 0
                    && serial.len() + board.console.output.len() > 16 << 20
                {
                    return Err("timer run exceeded 16 MiB of console output".into());
                }
                serial.extend_from_slice(&board.console.output);
            }
            Event::TimerSet(_) | Event::TimerEnabled => {}
            reset @ (Event::Shutdown | Event::Reboot) => {
                if board.machine.ctx().timer.enabled != 0 {
                    return Err(format!("{reset:?} before timer completion"));
                }
                return Ok(Some(reset));
            }
            Event::SystemFailure => return Err("SBI reset due to system failure".into()),
            Event::Budget => {
                return Err(format!(
                    "guest block limit reached at PC {:#018x}",
                    board.machine.ctx().exec.key
                ));
            }
        }
    }
    Ok(None)
}

const TIMER_LIMIT: u32 = 100_000_000;

pub fn run(bytes: &[u8], backends: &[Backend], timer: bool) -> Result<(), String> {
    let boot = Boot::supervisor(bytes)?;
    let mut first = None;
    let limit = if timer { TIMER_LIMIT } else { BLOCK_LIMIT };
    for &backend in backends {
        let name = backend.name();
        let mut board = Board::reset(&boot, backend)?;
        board.machine.ctx().timer.enabled = timer.into();
        board.machine.ctx().exec.left = limit;
        let mut serial = Vec::new();
        let result = execute(&mut board, &mut serial);
        let m = &mut board.machine;
        let c = m.ctx();
        let pc = c.exec.key;
        let blocks = limit - c.exec.left;
        let sys = c.sys;
        let mapped = c.sv39_fetch != 0;
        let check = c.timer;
        let dev = board.devices;
        let state = (
            pc,
            blocks,
            c.x,
            c.f,
            c.fcsr,
            c.reservation,
            sys,
            mapped,
            check,
        );
        let reason = match &result {
            Ok(None) => "Timer handled".to_owned(),
            Ok(Some(reset)) => format!("{reset:?} requested"),
            Err(e) => format!("FAIL {e}"),
        };
        let summary = format!(
            "{name:7} {reason} at PC {pc:#018x}, sv39_fetch={mapped} ticks={} idle_ticks={} timer_interrupts={}\n        {blocks} blocks executed, translations={} bytes={} flushes={} whp_returns={}",
            sys.time,
            sys.idle_ticks,
            sys.timer_interrupts,
            m.translations,
            m.vm.code_bytes,
            m.vm.cache.flushes,
            m.returns
        );
        if timer {
            let dir = std::path::Path::new("target/misa-rv64-sbi").join(name);
            let c = m.ctx();
            let status = format!(
                "{summary}
entry={:#018x} hart={} dtb={:#018x}
interrupted={:#018x} fired={} rearm_ra={:#018x} rearmed_at={} deadline={} return_pc={pc:#018x}
uart_bytes={} uart_accesses={} plic_accesses={}
system={sys:#x?}
x={:#x?}
f={:#x?}
fcsr={:#x} reservation={:#x}
paging={:?} faults={} refills={}
devices={dev:?}
",
                boot.entry,
                boot.x[10],
                boot.x[11],
                check.interrupted,
                check.fired,
                check.caller,
                check.at,
                check.rearmed,
                dev.uart_bytes,
                dev.uart_accesses,
                dev.plic_accesses,
                c.x,
                c.f,
                c.fcsr,
                c.reservation,
                c.paging,
                c.exec.faults,
                c.exec.refills
            );
            std::fs::create_dir_all(&dir)
                .and_then(|_| std::fs::write(dir.join("serial.log"), &serial))
                .and_then(|_| std::fs::write(dir.join("status.txt"), status))
                .map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        io::stdout().write_all(&serial).map_err(|e| e.to_string())?;
        println!("{summary}");
        let reset = result.map_err(|e| format!("{name}: {e}"))?;
        let state = (state, dev, reset, serial);
        let ram = m.vm.ram();
        if let Some((ref expected, ref previous)) = first {
            if &state != expected {
                return Err(format!(
                    "{name}: RV64 SBI state, device, reset or console mismatch at PC {pc:#018x}"
                ));
            }
            if let Some(i) = ram.iter().zip(previous).position(|(a, b)| a != b) {
                return Err(format!(
                    "{name}: RAM mismatch at PA {:#018x}",
                    CONFIG.base + i as u64
                ));
            }
        } else if backends.len() > 1 {
            first = Some((state, ram.to_vec()));
        }
    }
    Ok(())
}
