//! Bounded, noninteractive supervisor command.
use super::{system::Board, *};
use std::io::{self, Write};

pub(in crate::rv64) fn execute(board: &mut Board, serial: &mut Vec<u8>) -> Result<Event, String> {
    loop {
        match board.next_event()? {
            Event::Console => serial.extend_from_slice(&board.console.output),
            Event::TimerSet(_) | Event::TimerEnabled => {}
            reset @ (Event::Shutdown | Event::Reboot) => return Ok(reset),
            Event::SystemFailure => return Err("SBI reset due to system failure".into()),
            Event::Budget => {
                return Err(format!(
                    "guest block limit reached at PC {:#018x}",
                    board.machine.ctx().exec.key
                ));
            }
        }
    }
}

pub fn run(bytes: &[u8], backends: &[Backend]) -> Result<(), String> {
    let boot = Boot::supervisor(bytes)?;
    let mut first = None;
    for &backend in backends {
        let name = backend.name();
        let mut board = Board::reset(&boot, backend)?;
        let mut serial = Vec::new();
        let result = execute(&mut board, &mut serial);
        io::stdout().write_all(&serial).map_err(|e| e.to_string())?;
        let reset = result.map_err(|e| format!("{name}: {e}"))?;
        let m = &mut board.machine;
        let c = m.ctx();
        let pc = c.exec.key;
        let blocks = BLOCK_LIMIT - c.exec.left;
        let sys = c.sys;
        let mapped = c.sv39_fetch != 0;
        let state = (
            reset,
            serial,
            pc,
            blocks,
            c.x,
            c.f,
            c.fcsr,
            c.reservation,
            sys,
            mapped,
        );
        let ram = m.vm.ram();
        if let Some((ref expected, ref previous)) = first {
            if &state != expected {
                return Err(format!(
                    "{name}: RV64 SBI state, reset or console mismatch at PC {pc:#018x}"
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
        println!(
            "{name:7} {reset:?} requested at PC {pc:#018x}, sv39_fetch={mapped} ticks={} idle_ticks={} timer_interrupts={}",
            sys.time, sys.idle_ticks, sys.timer_interrupts
        );
        println!(
            "        {blocks} blocks executed, translations={} bytes={} flushes={} whp_returns={}",
            m.translations, m.vm.code_bytes, m.vm.cache.flushes, m.returns
        );
    }
    Ok(())
}
