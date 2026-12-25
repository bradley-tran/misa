use crate::{
    abi::{BLOCK_LIMIT, Backend, CODE_VA},
    machine::{DATA, DATA_PT, Machine, OTHER, Report, pte},
    sv32::{A, D, R, W},
};

// All programs are actual little-endian RV32 instruction words.
const SUM: &[u32] = &[
    0x4000_0537, // lui a0, 0x40000
    0x0080_0593, // addi a1, zero, 8
    0x0005_2603, // loop: lw a2, 0(a0)
    0x00b6_0633, // add a2, a2, a1
    0x00c5_2023, // sw a2, 0(a0)
    0xfff5_8593, // addi a1, a1, -1
    0xfe05_98e3, // bne a1, zero, loop
    0x0005_2683, // lw a3, 0(a0)
    0x0010_0073, // ebreak
];

const PROTECT: &[u32] = &[
    0x4000_1537, // lui a0, 0x40001 (read-only alias)
    0x0005_2583, // lw a1, 0(a0)
    0x0630_0613, // addi a2, zero, 99
    0x00c5_2023, // sw a2, 0(a0) -> store page fault
    0x0010_0693, // addi a3, zero, 1 (must never execute)
    0x0010_0073,
];

const REMAP: &[u32] = &[
    0x4000_0537, // lui a0, 0x40000
    0x0005_2583, // lw a1, 0(a0) -> 0
    0x4000_2637, // lui a2, 0x40002 (alias of the leaf page table)
    0x0000_26b7, // lui a3, 2
    0x8076_8693, // addi a3, a3, -2041 -> PTE 0x1807 for PA 0x6000
    0x00d6_2023, // sw a3, 0(a2)
    0x1200_0073, // sfence.vma zero, zero
    0x0005_2703, // lw a4, 0(a0) -> 42
    0x0010_0073,
];

pub const NAMES: [&str; 3] = ["sum", "protect", "remap"];

fn verify(name: &str, report: &Report) -> Result<String, String> {
    let cpu = &report.cpu;
    let data = report.ram[DATA / 4];
    let pages = &report.ram[DATA_PT / 4..];
    let (ok, result) = match name {
        "sum" => (
            cpu.scause == 0
                && cpu.x[13] == 36
                && data == 36
                && pages[0] == pte(DATA, R | W | A | D),
            format!("sum = {}, A/D set", cpu.x[13]),
        ),
        "protect" => (
            cpu.sepc == CODE_VA + 12
                && cpu.pc == cpu.stvec + 12
                && cpu.x[5..8] == [cpu.sepc, cpu.scause, cpu.stval]
                && cpu.scause == 15
                && cpu.stval == 0x4000_1000
                && cpu.x[12] == 99
                && cpu.x[13] == 0
                && data == 0
                && pages[1] == pte(DATA, R | A),
            format!(
                "guest caught store page fault at PC {:#x}, address {:#x}, memory unchanged",
                cpu.sepc, cpu.stval
            ),
        ),
        _ => (
            cpu.scause == 0
                && cpu.x[11] == 0
                && cpu.x[14] == 42
                && pages[0] == pte(OTHER, R | W | A)
                && pages[2] == pte(DATA_PT, R | W | A | D),
            format!(
                "same VA before/after SFENCE.VMA = {} / {}",
                cpu.x[11], cpu.x[14]
            ),
        ),
    };
    if !ok {
        return Err(format!(
            "{name} failed verification: {cpu:#x?}, data {data}, PTEs {:x?}",
            &pages[..3]
        ));
    }
    Ok(result)
}

pub fn run(name: &str, backends: &[Backend]) -> Result<(), String> {
    let program = match name {
        "sum" => SUM,
        "protect" => PROTECT,
        "remap" => REMAP,
        _ => {
            return Err(format!(
                "unknown demo {name:?}. Use sum, protect, remap or all."
            ));
        }
    };
    let mut first: Option<Report> = None;
    for &backend in backends {
        let report = Machine::new(program, backend)?.run()?;
        let result = verify(name, &report)?;
        if let Some(reference) = &first {
            reference
                .compare(&report)
                .map_err(|e| format!("{name} {}: {e}", backend.name()))?;
        }
        let cpu = report.cpu;
        let blocks = BLOCK_LIMIT - cpu.blocks_left;
        println!("{name:7} {:7} PASS  {result}", backend.name());
        println!(
            "        {blocks} blocks executed, {} translated ({} bytes), {} refills, {} local #PF, {} invalidations, {} WHP returns",
            report.translations,
            report.code_bytes,
            cpu.refills,
            cpu.faults,
            cpu.invalidations,
            report.whp_returns
        );
        if first.is_none() {
            first = Some(report);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an active WHP hypervisor"]
    fn backend_counters() {
        let _guard = crate::machine::WHP
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for backend in Backend::ALL {
            for (program, refills, faults, fences) in
                [(SUM, 2, 2, 0), (PROTECT, 1, 2, 0), (REMAP, 3, 3, 1)]
            {
                let report = Machine::new(program, backend).unwrap().run().unwrap();
                let c = report.cpu;
                assert_eq!(c.refills, refills);
                assert_eq!(
                    c.faults,
                    if backend == Backend::Shadow {
                        faults
                    } else {
                        0
                    }
                );
                assert_eq!(c.invalidations, fences);
                assert_eq!(report.whp_returns, report.translations + 1);
                if program == SUM {
                    assert_eq!((BLOCK_LIMIT - c.blocks_left, report.translations), (9, 3));
                }
            }
        }
    }
}
