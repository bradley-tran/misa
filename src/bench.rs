//! Each trial owns a fresh partition. Only the synchronous run to EBREAK
//! is timed for each execution phase. All checks and reporting happen outside.
pub(crate) mod stats;
mod workload;

use crate::{
    abi::{BREAK, Backend, CODE_VA, Cpu, SHADOW_SPAN},
    machine::Machine,
};
use std::{fmt::Write, fs, path::Path, process::Command, time::Instant};
use workload::{Batch, Case, Kind, Program};

const VARIANTS: usize = Backend::BENCH.len();

struct Phase {
    batch: Batch,
    ns: u64,
    cpu: Cpu,
}

struct Trial {
    startup_ns: u64,
    translation_ns: u64,
    translations: usize,
    code_bytes: usize,
    phases: [Phase; 2],
}

fn elapsed(start: Instant) -> u64 {
    start.elapsed().as_nanos() as u64
}

// Place one live mapping in each requested shadow table immediately before
// a single-fence measurement. Only CPU inputs are reset between these runs.
fn populate(
    vm: &mut Machine,
    program: &Program,
    initial: Cpu,
    backend: Backend,
) -> Result<(), String> {
    let [start, end] = program.population_pcs();
    let n = program.case.pages;
    let mut input = Cpu {
        pc: start,
        blocks_left: n + 1,
        ..initial
    };
    input.x[11] = n;
    input.x[15] = SHADOW_SPAN as u32;
    *vm.cpu() = input;
    vm.redispatch()?;
    let port = vm.enter()?;
    let cpu = vm.cpu();
    if port != BREAK
        || cpu.pc != end
        || cpu.blocks_left != 0
        || cpu.scause != 0
        || cpu.x[10] != n.wrapping_mul(SHADOW_SPAN as u32)
        || cpu.x[11] != 0
        || cpu.x[13] != n * 42
        || cpu.refills != n
        || cpu.faults != if backend.is_shadow() { n } else { 0 }
        || cpu.invalidations != 0
    {
        return Err(format!("failed to populate {n} tables: {cpu:#x?}"));
    }
    Ok(())
}

fn trial(program: &Program, backend: Backend) -> Result<Trial, String> {
    let start = Instant::now();
    let mut vm = Machine::new(&program.words, backend)?;
    program.setup(vm.ram());
    let startup_ns = elapsed(start);
    let initial = *vm.cpu();

    let start = Instant::now();
    for &index in &program.starts {
        let clear = program.case.kind == Kind::Clear && index == 0;
        vm.translate(CODE_VA + index as u32 * 4, clear)?;
    }
    let translation_ns = elapsed(start);

    let translations = vm.translations;
    let code_bytes = vm.code_bytes();

    // WHP first-touch costs can dwarf a local refill. Touch every data
    // page first, then discard only guest mappings, outside the timer.
    if program.case.pages > 0 {
        let reset = if program.case.kind == Kind::PopulatedFence {
            for pc in program.population_pcs() {
                vm.translate(pc, false)?;
            }
            populate(&mut vm, program, initial, backend)?;
            CODE_VA // the timed block is already a single fence and EBREAK
        } else {
            let pilot = Case {
                reuse: 1,
                ..program.case
            }
            .batch(false)?;
            program.prepare(vm.cpu(), pilot);
            if vm.enter()? != BREAK {
                return Err("unexpected translation in priming pass".into());
            }
            let cpu = *vm.cpu();
            program.verify(&cpu, vm.ram(), backend, pilot)?;
            let pc = program.end_pc() + 4;
            vm.translate(pc, false)?;
            pc
        };
        *vm.cpu() = Cpu {
            pc: reset,
            ..initial
        };
        vm.redispatch()?;
        if vm.enter()? != BREAK || vm.cpu().invalidations != 1 || vm.cpu().pc != reset + 4 {
            return Err("failed to reset mappings".into());
        }
        program.setup(vm.ram());
    } else {
        vm.cpu().pc = program.end_pc();
        if vm.enter()? != BREAK || vm.cpu().pc != program.end_pc() {
            return Err("failed to prime cached EBREAK".into());
        }
    }
    let mut phase = |warm| -> Result<Phase, String> {
        let batch = program.case.batch(warm)?;
        if program.case.kind == Kind::PopulatedFence {
            populate(&mut vm, program, initial, backend)?;
        }
        *vm.cpu() = initial;
        program.prepare(vm.cpu(), batch);
        vm.redispatch()?;
        let start = Instant::now();
        let port = vm.enter()?;
        let ns = elapsed(start);
        if port != BREAK {
            return Err(format!("unexpected translation exit at {:#x}", vm.cpu().pc));
        }
        let cpu = *vm.cpu();
        program.verify(&cpu, vm.ram(), backend, batch)?;
        if program.case.kind.sweep() {
            vm.verify_cleared((0..program.case.pages).map(|i| i * SHADOW_SPAN as u32))?;
        }
        Ok(Phase { batch, ns, cpu })
    };
    let phases = [phase(false)?, phase(true)?];
    Ok(Trial {
        startup_ns,
        translation_ns,
        translations,
        code_bytes,
        phases,
    })
}

fn metadata(rounds: usize, quick: bool) -> Result<Vec<u8>, String> {
    let details = format!(
        "seed = '0x{:08X}'
            warm_min_steps = {}
            remaps = {}
            sweep_passes = {}
            sweep_stride_bytes = {SHADOW_SPAN}",
        workload::SEED,
        workload::WARM_STEPS,
        workload::REMAPS,
        workload::SWEEP_PASSES
    );
    host_info(rounds, quick, &details)
}

pub(crate) fn host_info(rounds: usize, quick: bool, details: &str) -> Result<Vec<u8>, String> {
    // Query the local Windows registry once, before any measured work.
    let script = format!(
        r#"
        $ErrorActionPreference = 'Stop'
        [Console]::OutputEncoding = [Text.UTF8Encoding]::new()
        $os = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
        $cpu = Get-ItemProperty 'HKLM:\HARDWARE\DESCRIPTION\System\CentralProcessor\0'
        [ordered]@{{
            misa = '{}'
            started_utc = [DateTime]::UtcNow.ToString('o')
            cpu = $cpu.ProcessorNameString.Trim()
            windows_build = "$($os.CurrentBuildNumber).$($os.UBR)"
            rustc = '{}'
            profile = '{}'
            {details}
            warmup_rounds = 1
            measured_rounds = {rounds}
            quick = ${quick}
        }} | ConvertTo-Json
    "#,
        env!("CARGO_PKG_VERSION"),
        env!("MISA_RUSTC"),
        env!("MISA_PROFILE"),
    );
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .map_err(|e| format!("cannot query host metadata: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "host metadata: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(out.stdout)
}

pub fn run(quick: bool) -> Result<(), String> {
    if !quick && env!("MISA_PROFILE") != "release" {
        return Err("use cargo run --release -- bench for reference measurements".into());
    }
    let rounds = if quick { 3 } else { 11 };
    let host = metadata(rounds, quick)?;
    let cases = workload::cases(quick);
    let mut csv = String::from(
        "workload,pages,reuse,backend,round,order,startup_ns,translation_ns,translated_blocks,code_bytes,phase,steps,target_accesses,pte_stores,elapsed_ns,blocks,refills,local_faults,invalidations,whp_returns\n",
    );
    let mut stats = stats::Summary::new();
    for (i, &case) in cases.iter().enumerate() {
        if i % 10 == 0 || i + 1 == cases.len() {
            eprintln!(
                "case {}/{}  {}  pages={}  reuse={}",
                i + 1,
                cases.len(),
                case.kind.name(),
                case.pages,
                case.reuse
            );
        }
        let program = Program::new(case);
        let mut samples: [Vec<Trial>; VARIANTS] =
            std::array::from_fn(|_| Vec::with_capacity(rounds));
        for round in 0..=rounds {
            for order in 0..VARIANTS {
                let index = (order + round + i) % VARIANTS;
                let backend = Backend::BENCH[index];
                let t = trial(&program, backend)
                    .map_err(|e| format!("{case:?}, {} round {round}: {e}", backend.name()))?;
                if round == 0 {
                    continue;
                }
                for p in &t.phases {
                    let b = p.batch;
                    let c = p.cpu;
                    // The checked single enter above guarantees one timed return.
                    writeln!(
                        csv,
                        "{},{},{},{},{round},{order},{},{},{},{},{},{},{},{},{},{},{},{},{},1",
                        case.kind.name(),
                        case.pages,
                        case.reuse,
                        backend.name(),
                        t.startup_ns,
                        t.translation_ns,
                        t.translations,
                        t.code_bytes,
                        if b.warm { "warm" } else { "cold" },
                        b.steps,
                        b.accesses,
                        b.pte_stores,
                        p.ns,
                        b.blocks - c.blocks_left,
                        c.refills,
                        c.faults,
                        c.invalidations
                    )
                    .unwrap();
                }
                samples[index].push(t);
            }
        }
        stats.add(case, &samples);
    }
    let dir = Path::new("target/misa-bench");
    let dir = if quick {
        dir.join("quick")
    } else {
        dir.to_owned()
    };
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    for (name, contents) in [
        ("host.json", host.as_slice()),
        ("samples.csv", csv.as_bytes()),
        ("summary.csv", stats.csv.as_bytes()),
        ("comparison.md", stats.markdown().as_bytes()),
    ] {
        fs::write(dir.join(name), contents).map_err(|e| format!("{name}: {e}"))?;
    }
    println!(
        "Verified {} trials. Results in {}",
        rounds * cases.len() * VARIANTS,
        dir.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an active WHP hypervisor"]
    fn cached_batches_cover_capacity_eviction_writes_and_remaps() {
        let _guard = crate::machine::WHP
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for case in workload::cases(true) {
            let program = Program::new(case);
            for backend in Backend::BENCH {
                let t = trial(&program, backend).unwrap();
                assert_eq!(t.translations, program.starts.len());
                if case.kind == Kind::FirstWrite && case.pages == 257 {
                    let cold = &t.phases[0];
                    let warm = &t.phases[1];
                    let misses = match backend {
                        Backend::Shadow | Backend::ShadowFull | Backend::Tlb1024 => 0,
                        Backend::Tlb64 => 257,
                        Backend::Tlb256 => 2,
                    };
                    assert_eq!(cold.cpu.refills, 514 + misses * (case.reuse - 1));
                    assert_eq!(warm.cpu.refills, misses * (warm.batch.steps / 257));
                }
            }
        }
    }
}
