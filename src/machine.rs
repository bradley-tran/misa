//! Load a small, fixed-layout S-mode machine. The guest's code page is
//! immutable in the demo programs. Only data translations change.
use crate::{
    abi::*,
    jit,
    sv32::{self, *},
    whp::Vm,
};

const IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/runtime.exe"));
const ROOT: usize = PAGE;
const CODE_PT: usize = 2 * PAGE;
const DATA_PT: usize = 3 * PAGE;
const ROM: usize = 4 * PAGE;
const DATA: usize = 5 * PAGE;
const OTHER: usize = 6 * PAGE;
const DATA_VA: usize = 0x4000_0000;
// Terminal guest handler. Read the saved trap state into t0..t2, then
// stop at EBREAK so the host can verify what the guest observed.
const HANDLER: [u32; 4] = [0x1410_22f3, 0x1420_2373, 0x1430_23f3, 0x0010_0073];
const VECTOR_OFFSET: usize = PAGE - size_of_val(&HANDLER);

fn put64(mem: &mut [u8], at: usize, value: u64) {
    mem[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

fn setup_x64(mem: &mut [u8]) -> (u64, u64) {
    mem[RUNTIME..RUNTIME + IMAGE.len()].copy_from_slice(IMAGE);
    let vectors = env!("MISA_VECTORS").parse::<usize>().unwrap();
    let dispatch = u64::from_le_bytes(IMAGE[vectors..vectors + 8].try_into().unwrap());
    let handler = u64::from_le_bytes(IMAGE[vectors + 8..vectors + 16].try_into().unwrap());
    let trap = u64::from_le_bytes(IMAGE[vectors + 16..vectors + 24].try_into().unwrap());

    // One PML4 entry. The first four PDPT entries cover 4 GiB of 4 KiB
    // shadow pages. All leaves are absent until the first access.
    put64(mem, 0x1000, 0x2003);
    for i in 0..4 {
        put64(mem, 0x2000 + 8 * i, (0x3000 + i * PAGE) as u64 | 3);
    }
    for i in 0..2048 {
        put64(mem, 0x3000 + 8 * i, (SHADOW + i * PAGE) as u64 | 3);
    }
    // 2 MiB pages directly map partition RAM above the RV32 window.
    put64(mem, 0x2000 + 4 * 8, 0x7003);
    for i in 0..MEMORY_SIZE / (2 << 20) {
        put64(mem, 0x7000 + 8 * i, ((i as u64) << 21) | 0x83);
    }
    put64(mem, GDT + 8, 0x00af_9b00_0000_ffff);
    put64(mem, GDT + 16, 0x00cf_9300_0000_ffff);
    // IDT vector 14, present 64-bit interrupt gate using CS=8.
    let gate = IDT + 14 * 16;
    put64(
        mem,
        gate,
        (handler & 0xffff) | 0x8e00_0008_0000 | ((handler & 0xffff_0000) << 32),
    );
    put64(mem, gate + 8, handler >> 32);
    (dispatch, trap)
}

fn ram(mem: &mut [u8]) -> &mut [u32] {
    // SAFETY: VirtualAlloc is page aligned, as are the offset and length.
    let bytes = &mut mem[RAM..RAM + RAM_SIZE];
    unsafe { std::slice::from_raw_parts_mut(bytes.as_mut_ptr().cast(), RAM_SIZE / 4) }
}

fn cpu(mem: &mut [u8]) -> &mut Cpu {
    // SAFETY: Cpu is repr(C) with only integer fields, STATE is page aligned.
    let bytes = &mut mem[STATE..STATE + size_of::<Cpu>()];
    unsafe { &mut *bytes.as_mut_ptr().cast() }
}

fn pte(pa: usize, flags: u32) -> u32 {
    ((pa as u32 >> 12) << 10) | V | flags
}

fn setup_guest(mem: &mut [u8], program: &[u32]) {
    *cpu(mem) = Cpu {
        pc: CODE_VA,
        satp: MODE | (ROOT / PAGE) as u32,
        stvec: CODE_VA + VECTOR_OFFSET as u32,
        blocks_left: BLOCK_LIMIT,
        ..Cpu::default()
    };
    let words = ram(mem);
    words[ROOT / 4] = pte(CODE_PT, 0);
    words[ROOT / 4 + (DATA_VA >> 22)] = pte(DATA_PT, 0);
    words[CODE_PT / 4 + CODE_VA as usize / PAGE] = pte(ROM, X | R);
    words[DATA_PT / 4] = pte(DATA, R | W);
    words[DATA_PT / 4 + 1] = pte(DATA, R); // read-only alias
    words[DATA_PT / 4 + 2] = pte(DATA_PT, R | W); // for the remap demo
    words[OTHER / 4] = 42;
    words[ROM / 4..ROM / 4 + program.len()].copy_from_slice(program);
    words[(ROM + VECTOR_OFFSET) / 4..(ROM + PAGE) / 4].copy_from_slice(&HANDLER);
}

fn translate(mem: &mut [u8], next: &mut usize) -> Result<(), String> {
    let Cpu { pc, satp, .. } = *cpu(mem);
    let offset = pc.wrapping_sub(CODE_VA) as usize;
    if offset >= PAGE || !offset.is_multiple_of(4) {
        return Err(format!("PC {pc:#010x} outside the aligned demo code page"));
    }
    let words = ram(mem);
    let fetch = sv32::walk(words, satp, pc, Access::Fetch)
        .map_err(|cause| format!("instruction fetch failed at {pc:#010x}, scause={cause}"))?;
    let code = jit::translate(pc, &words[fetch.pa / 4..(fetch.pa + PAGE - offset) / 4])?;
    let end = *next + code.len();
    if end > SHADOW {
        return Err("translation cache full".into());
    }
    mem[*next..end].copy_from_slice(&code);
    put64(mem, DISPATCH_TABLE + offset * 2, (HIGH + *next) as u64);
    *next = end;
    Ok(())
}

#[derive(Debug)]
pub struct Report {
    pub cpu: Cpu,
    pub data: u32,
    pub data_pte: u32,
    pub translations: usize,
    pub code_bytes: usize,
    pub whp_returns: usize,
}

pub fn run(program: &[u32]) -> Result<Report, String> {
    if program.is_empty() || program.len() > VECTOR_OFFSET / 4 {
        return Err("demo must fit before the code page's trap vector".into());
    }
    let mut vm = Vm::new()?;
    let (dispatch, trap) = setup_x64(vm.memory());
    setup_guest(vm.memory(), program);
    vm.start(dispatch, trap)?;
    let mut next = CODE_CACHE;
    let mut translations = 0;
    let mut whp_returns = 0;
    loop {
        let port = vm.run()?;
        whp_returns += 1;
        match port {
            TRANSLATE => {
                translate(vm.memory(), &mut next)?;
                translations += 1;
                vm.redispatch(dispatch)?;
            }
            BREAK => {
                let state = *cpu(vm.memory());
                let words = ram(vm.memory());
                return Ok(Report {
                    cpu: state,
                    data: words[DATA / 4],
                    data_pte: words[DATA_PT / 4],
                    translations,
                    code_bytes: next - CODE_CACHE,
                    whp_returns,
                });
            }
            BUDGET => return Err("guest block limit reached".into()),
            BUG => return Err("unexpected fault or panic in Ring 0 runtime".into()),
            _ => return Err(format!("unknown runtime exit port {port:#x}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Concurrent WHP partition setup in one test process can return
    // ERROR_VID_PARTITION_ALREADY_EXISTS. Serialize hardware tests only.
    static WHP: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    #[ignore = "requires an active WHP hypervisor"]
    fn demos() {
        let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
        for name in crate::demo::NAMES {
            crate::demo::run(name).unwrap();
        }
    }

    #[test]
    #[ignore = "requires an active WHP hypervisor"]
    fn misaligned_access_traps_before_touching_memory() {
        let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
        for (word, cause) in [(0x0015_2583, 4), (0x00a5_20a3, 6)] {
            let result = run(&[0x4000_0537, word, 0x0010_0073]).unwrap();
            assert_eq!(result.cpu.x[5..8], [CODE_VA + 4, cause, 0x4000_0001]);
            assert_eq!(result.cpu.faults, 0);
            assert_eq!(result.data, 0);
        }
    }

    #[test]
    #[ignore = "requires an active WHP hypervisor"]
    fn load_into_x0_still_faults_and_address_wraps() {
        let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
        // addi zero,zero,1; lw zero,-4(zero); ebreak
        let result = run(&[0x0010_0013, 0xffc0_2003, 0x0010_0073]).unwrap();
        assert_eq!(result.cpu.x[0], 0);
        assert_eq!(result.cpu.x[5..8], [CODE_VA + 4, 13, 0xffff_fffc]);
        assert_eq!(result.cpu.faults, 1);
    }

    #[test]
    #[ignore = "requires an active WHP hypervisor"]
    fn execution_budget_bounds_a_cached_loop() {
        let _guard = WHP.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(
            run(&[0x0000_0063]).unwrap_err(),
            "guest block limit reached"
        );
    }
}
