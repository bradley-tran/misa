use crate::{
    abi::{BLOCK_LIMIT, CODE_VA},
    machine::{self, Report},
    sv32::{A, D},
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

pub fn run(name: &str) -> Result<(), String> {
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
    let report = machine::run(program)?;
    let Report {
        cpu,
        translations,
        code_bytes,
        ..
    } = report;
    let blocks = BLOCK_LIMIT - cpu.blocks_left;
    let (ok, result) = match name {
        "sum" => (
            cpu.scause == 0
                && cpu.x[13] == 36
                && report.data == 36
                && report.data_pte & (A | D) == A | D
                && cpu.faults == 2
                && blocks == 9
                && translations == 3,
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
                && report.data == 0
                && cpu.faults == 2,
            format!(
                "guest caught store page fault at PC {:#x}, address {:#x}, memory unchanged",
                cpu.sepc, cpu.stval
            ),
        ),
        _ => (
            cpu.scause == 0 && cpu.x[11] == 0 && cpu.x[14] == 42 && cpu.faults == 3,
            format!(
                "same VA before/after SFENCE.VMA = {} / {}",
                cpu.x[11], cpu.x[14]
            ),
        ),
    };
    if !ok || report.whp_returns != translations + 1 {
        return Err(format!("{name} failed verification: {report:#x?}"));
    }
    println!("{name:7} PASS  {result}");
    println!(
        "        {blocks} blocks executed, {translations} translated ({code_bytes} bytes), {} local #PF, {} WHP returns",
        cpu.faults, report.whp_returns
    );
    Ok(())
}
