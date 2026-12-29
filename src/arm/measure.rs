use super::{reference::Expected, traces::Trace, *};
use crate::bench::{host_info, stats::quartiles};
use std::{fmt::Write, fs, path::Path, time::Instant};

mod guided;
pub use guided::run_guided;

struct Trial {
    ns: [u64; 2],
    bytes: usize,
    translation_ns: u64,
    spills: [usize; 2],
    pretranslated: usize,
    translations: [usize; 2],
    returns: [usize; 2],
}

fn verify_phase(
    vm: &mut FlatVm,
    expected: &Expected,
    port: u8,
    backend: Backend,
    refills: u32,
) -> Result<(), String> {
    expected.verify(vm, port)?;
    let ctx = vm.context();
    let faults = if backend.is_shadow() { refills } else { 0 };
    if ctx.refills != refills || ctx.faults != faults {
        return Err(format!("unexpected refill counters {ctx:?}"));
    }
    Ok(())
}

// Translation, backing-page touches, input resets, WHP register setup and
// full architectural comparisons all stay outside the two timed intervals.
fn trial(
    trace: &Trace,
    expected: &Expected,
    variant: Variant,
    backend: Backend,
    refills: [u32; 2],
) -> Result<Trial, String> {
    let start = Instant::now();
    let plan = variant.plan();
    let blocks = translate(&trace.words, &plan, backend, BLOCK_WORDS)?;
    let translation_ns = start.elapsed().as_nanos() as u64;
    let mut vm = FlatVm::new(backend, &plan, &blocks)?;
    vm.prepare(BASE as u64 + 4 * (trace.words.len() - 1) as u64, 1)?;
    if vm.run()? != BREAK {
        return Err("failed to prime terminal block".into());
    }
    let mut ns = [0; 2];
    let mut spills = [0; 2];
    for phase in 0..2 {
        *state(&mut vm) = trace.input;
        vm.ram().copy_from_slice(&trace.ram);
        vm.prepare(BASE.into(), expected.blocks)?;
        let start = Instant::now();
        let port = vm.run()?;
        ns[phase] = start.elapsed().as_nanos() as u64;
        verify_phase(&mut vm, expected, port, backend, refills[phase])?;
        // Both paths save the volatile bindings on a miss. Shadow does so
        // inside the fixed seven-register #PF frame, even with zero pins.
        spills[phase] = plan.volatile_count() * refills[phase] as usize;
    }
    Ok(Trial {
        ns,
        bytes: vm.code_bytes,
        translation_ns,
        spills,
        pretranslated: blocks.len(),
        translations: [0; 2],
        returns: [1; 2],
    })
}

pub fn run(quick: bool) -> Result<(), String> {
    if !quick && env!("MISA_PROFILE") != "release" {
        return Err("use cargo run --release -- bench arm for reference measurements".into());
    }
    let rounds = if quick { 3 } else { 11 };
    let n = if quick { 4096 } else { 65536 };
    let host = host_info(
        rounds,
        quick,
        &format!("experiment = 'arm-registers'\n            iterations = {n}"),
    )?;
    let mut csv = String::from(
        "workload,backend,variant,phase,round,order,iterations,instructions,blocks,translation_ns,code_bytes,elapsed_ns,register_reads,register_writes,entry_loads,exit_stores,spills,reloads,refills,local_faults,whp_returns\n",
    );
    let mut summary = String::from(
        "workload,backend,variant,phase,code_bytes,register_reads,register_writes,spills,reloads,q1_ns,median_ns,q3_ns,paired_memory_q1_ns,paired_memory_median_ns,paired_memory_q3_ns,paired_legacy_median_ns\n",
    );
    for (i, name) in traces::NAMES.into_iter().enumerate() {
        let trace = traces::make(name, n);
        let expected = reference::run(&trace, BLOCK_WORDS);
        let iterations = if name == "empty" { 1 } else { n };
        for backend in BACKENDS {
            let refills = expected.refills(backend);
            let mut samples: [Vec<Trial>; VARIANTS.len()] =
                std::array::from_fn(|_| Vec::with_capacity(rounds));
            for round in 0..=rounds {
                for order in 0..VARIANTS.len() {
                    let index = (order + i + round) % VARIANTS.len();
                    let variant = VARIANTS[index];
                    let t = trial(&trace, &expected, variant, backend, refills).map_err(|e| {
                        format!(
                            "{} {backend:?} {} round {round}: {e}",
                            trace.name, variant.name
                        )
                    })?;
                    if round == 0 {
                        continue;
                    }
                    let pins = variant.pinned.len();
                    let reads = variant.unpinned(&expected.reads);
                    let writes = variant.unpinned(&expected.writes);
                    for (p, phase) in ["cold", "warm"].into_iter().enumerate() {
                        let faults = if backend.is_shadow() { refills[p] } else { 0 };
                        let saves = t.spills[p];
                        writeln!(
                            csv,
                            "{name},{},{},{phase},{round},{order},{iterations},{},{},{},{},{},{reads},{writes},{pins},{pins},{saves},{saves},{},{faults},1",
                            backend.name(),
                            variant.name,
                            expected.instructions,
                            expected.blocks,
                            t.translation_ns,
                            t.bytes,
                            t.ns[p],
                            refills[p],
                        )
                        .unwrap();
                    }
                    samples[index].push(t);
                }
            }
            for (p, phase) in ["cold", "warm"].into_iter().enumerate() {
                let time = |t: &Trial| t.ns[p] as f64 / iterations as f64;
                let mut medians = Vec::new();
                for (variant, ts) in VARIANTS.iter().zip(&samples) {
                    let q = quartiles(ts.iter().map(time));
                    let paired = |idx: usize| {
                        quartiles(ts.iter().zip(&samples[idx]).map(|(a, b)| time(a) - time(b)))
                    };
                    let memory = paired(1);
                    let legacy = paired(0);
                    let reads = variant.unpinned(&expected.reads);
                    let writes = variant.unpinned(&expected.writes);
                    let saves = ts[0].spills[p];
                    writeln!(
                        summary,
                        "{name},{},{},{phase},{},{reads},{writes},{saves},{saves},{:.5},{:.5},{:.5},{:.5},{:.5},{:.5},{:.5}",
                        backend.name(),
                        variant.name,
                        ts[0].bytes,
                        q.low,
                        q.median,
                        q.high,
                        memory.low,
                        memory.median,
                        memory.high,
                        legacy.median,
                    )
                    .unwrap();
                    medians.push(format!("{}={:.2}", variant.name, q.median));
                }
                if p == 1 {
                    println!(
                        "{name:12} {:7} warm ns/iteration  {}",
                        backend.name(),
                        medians.join("  ")
                    );
                }
            }
        }
    }
    let root = Path::new("target/misa-bench/arm");
    let dir = if quick {
        root.join("quick")
    } else {
        root.to_owned()
    };
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    for (file, data) in [
        ("host.json", host.as_slice()),
        ("samples.csv", csv.as_bytes()),
        ("summary.csv", summary.as_bytes()),
    ] {
        fs::write(dir.join(file), data).map_err(|e| e.to_string())?;
    }
    println!(
        "Verified {} measured trials. Results in {}",
        rounds * traces::NAMES.len() * BACKENDS.len() * VARIANTS.len(),
        dir.display()
    );
    Ok(())
}
