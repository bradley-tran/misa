//! Compare the independent costs of retaining roots and promoting sections.
//! All four trials share guest inputs, translation-cache layout and clocks.
use super::*;
use std::collections::BTreeMap;
mod probes;

#[derive(Clone, Copy)]
struct VariantConfig {
    name: &'static str,
    backend: Backend,
    policy: Policy,
}

const CONFIGS: [VariantConfig; 4] = [
    VariantConfig {
        name: "shadow",
        backend: Backend::Shadow,
        policy: Policy::Single,
    },
    VariantConfig {
        name: "retained-4k",
        backend: Backend::Shadow,
        policy: Policy::Retained,
    },
    VariantConfig {
        name: "retained-2m",
        backend: Backend::Shadow,
        policy: Policy::Large,
    },
    VariantConfig {
        name: "tlb256",
        backend: Backend::Tlb256,
        policy: Policy::Single,
    },
];
const WORK: [&str; 7] = [
    "svc",
    "irq",
    "ttbr",
    "sections",
    "fragmented",
    "ram",
    "disk",
];
const MAP_COLUMNS: &str = "root_hits,root_misses,root_switches,evictions,cr3_reloads,invalidations,pool_resets,large_installations,peak_leaf_tables";

struct Measurement {
    meter: Meter,
    serial: Vec<Vec<u8>>,
    operations: u32,
}

impl Measurement {
    fn architectural_state(&mut self) {
        // Other paired comparisons require these counters to agree. Here
        // they're the quantities being measured, preserved in samples.csv.
        for (_, s) in &mut self.meter.states {
            s.faults = 0;
            s.refills = 0;
        }
    }

    fn compare(&self, other: &Self) -> Result<(), String> {
        self.meter.compare(&other.meter)?;
        if self.serial != other.serial || self.operations != other.operations {
            return Err("ARM serial transcripts or operation counts differ".into());
        }
        Ok(())
    }
}

fn linux_trial(
    kernel: &[u8],
    dtb: &[u8],
    seed: Option<&Path>,
    logs: &Path,
    variant: VariantConfig,
    check_ram: bool,
) -> Result<Measurement, String> {
    let mut meter = trial(
        variant.backend,
        kernel,
        dtb,
        Mode::Bench,
        logs,
        seed,
        Trial::Roots {
            policy: variant.policy,
            check_ram,
        },
    )?;
    let phases = if seed.is_some() {
        &DISK_PHASES[..]
    } else {
        &RAM_PHASES[..]
    };
    if !meter
        .samples
        .iter()
        .map(|s| s.phase)
        .eq(phases.iter().copied())
    {
        return Err("incomplete ARM measurements".into());
    }
    let mut serial = vec![fs::read(logs.join("serial.log")).map_err(|e| e.to_string())?];
    if seed.is_some() {
        serial.push(fs::read(logs.join("boot-2/serial.log")).map_err(|e| e.to_string())?);
    } else {
        let [boot, shell] = [meter.samples[0], meter.samples[1]];
        let mut delta = boot.delta;
        accumulate(&mut delta, shell.delta);
        meter.samples.push(Timing {
            phase: "boot_shell",
            ns: boot.ns + shell.ns,
            delta,
            local: shell.local,
        });
    }
    Ok(Measurement {
        meter,
        serial,
        operations: 1,
    })
}

type Times = [Vec<u64>; 4];
type Results = BTreeMap<(&'static str, &'static str), Times>;

fn median(values: &[u64]) -> f64 {
    quartiles(values.iter().map(|&v| v as f64)).median
}

fn wins(base: &[u64], candidate: &[u64]) -> usize {
    base.iter().zip(candidate).filter(|(a, b)| b < a).count()
}

// The geometric mean is monotone in the product. Keep the 4 KiB
// candidate on an exact tie. TLB256 is a reference, never a candidate.
fn winner(ram: &Times, disk: &Times) -> usize {
    let mut best = 0;
    let mut score = f64::INFINITY;
    for i in [1, 2] {
        let mut qualifies = false;
        let mut product = 1.;
        for t in [ram, disk] {
            let ratio = median(&t[i]) / median(&t[0]);
            qualifies |= ratio <= 0.95 && wins(&t[0], &t[i]) >= 9;
            if ratio > 1.02 {
                qualifies = false;
                break;
            }
            product *= ratio;
        }
        if qualifies && product < score {
            score = product;
            best = i;
        }
    }
    best
}

fn summarize(dir: &Path, results: Results, quick: bool) -> Result<(), String> {
    let mut csv = fs::File::create(dir.join("summary.csv")).map_err(|e| e.to_string())?;
    writeln!(csv,"workload,phase,variant,rounds,q1_ns,median_ns,q3_ns,paired_q1_ns,paired_median_ns,paired_q3_ns,reduction_pct,wins").map_err(|e| e.to_string())?;
    for ((work, phase), times) in &results {
        for (i, t) in times.iter().enumerate() {
            let q = quartiles(t.iter().map(|&a| a as f64));
            let d = quartiles(t.iter().zip(&times[0]).map(|(&a, &b)| a as f64 - b as f64));
            writeln!(
                csv,
                "{work},{phase},{},{},{},{},{},{},{},{},{:.4},{}",
                CONFIGS[i].name,
                t.len(),
                q.low,
                q.median,
                q.high,
                d.low,
                d.median,
                d.high,
                100. * (1. - q.median / median(&times[0])),
                wins(&times[0], t)
            )
            .map_err(|e| e.to_string())?;
        }
    }
    if !quick {
        let best = winner(
            &results[&("ram", "boot_shell")],
            &results[&("disk", "session")],
        );
        println!(
            "ARM shadow default selected by the Linux gate: {}",
            CONFIGS[best].name
        );
    }
    println!("ARM shadow comparison in {}", dir.display());
    Ok(())
}

pub(super) fn run(kernel: &[u8], disk_dtb: &[u8], quick: bool, seed: &Path) -> Result<(), String> {
    let ram_dtb = device_tree(false).map_err(|e| e.to_string())?;
    let mut dir = Path::new("target/misa-bench/linux/arm/compare-shadow-roots").to_owned();
    if quick {
        dir.push("quick");
    }
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let rounds = if quick { 3 } else { 11 };
    let info = host_info(
        rounds,
        quick,
        &format!(
            "arch = 'arm'
            ram_mib = 128
            disk_mib = 32
            roots = {}
            shadow_leaf_bytes = {SHADOW_SIZE}
            pcid = $false
            ram_l2_bytes = {L2_SIZE}
            disk_l2_bytes = {}
            kernel_bytes = {}",
            shadow::COUNT,
            CacheLayout::ARM_DISK.size(),
            kernel.len()
        ),
    )?;
    fs::write(dir.join("host.json"), info).map_err(|e| e.to_string())?;
    let mut csv = fs::File::create(dir.join("samples.csv")).map_err(|e| e.to_string())?;
    writeln!(csv,"round,order,workload,phase,variant,operations,elapsed_ns,ns_per_operation,{COLUMNS},{DISK_COLUMNS},guest_prefetch_aborts,guest_data_aborts,{MAP_COLUMNS}").map_err(|e| e.to_string())?;
    let mut results = Results::new();
    for round in 0..=rounds {
        for (offset, name) in WORK.into_iter().enumerate() {
            println!("ARM shadow round {round}/{rounds} {name}");
            let mut first: Option<Measurement> = None;
            for pos in 0..4 {
                let i = (pos + round + offset) % 4;
                let config = CONFIGS[i];
                let logs = dir
                    .join("logs")
                    .join(round.to_string())
                    .join(name)
                    .join(config.name);
                let label = format!("round {round} {name} {}", config.name);
                let check_ram = round == 0;
                let mut run = match name {
                    "ram" => linux_trial(kernel, &ram_dtb, None, &logs, config, check_ram),
                    "disk" => linux_trial(kernel, disk_dtb, Some(seed), &logs, config, check_ram),
                    _ => probes::run(name, config, quick, check_ram),
                }
                .map_err(|e| format!("{label}: {e}"))?;
                run.architectural_state();
                if let Some(reference) = &first {
                    reference
                        .compare(&run)
                        .map_err(|e| format!("{label}: {e}"))?;
                }
                if round != 0 {
                    for s in &run.meter.samples {
                        let row = results.entry((name, s.phase)).or_default();
                        row[i].push(s.ns);
                        let count = run.operations;
                        let mut line = format!(
                            "{round},{pos},{name},{},{},{count},{},{:.4}",
                            s.phase,
                            config.name,
                            s.ns,
                            s.ns as f64 / count as f64
                        );
                        for v in s.delta[..WHP_COLUMNS].iter().chain(&s.delta[MAPPING..]) {
                            use std::fmt::Write;
                            write!(line, ",{v}").unwrap();
                        }
                        writeln!(csv, "{line}").map_err(|e| e.to_string())?;
                    }
                }
                if first.is_none() {
                    first = Some(run);
                }
            }
        }
    }
    summarize(&dir, results, quick)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_is_paired_inclusive_and_prefers_the_lower_product() {
        let mut ram: Times = std::array::from_fn(|_| vec![100; 11]);
        let mut disk = ram.clone();
        ram[1][..8].fill(95);
        assert_eq!(winner(&ram, &disk), 0);
        ram[1][8] = 95;
        disk[1].fill(102);
        assert_eq!(winner(&ram, &disk), 1);
        disk[1].fill(103);
        assert_eq!(winner(&ram, &disk), 0);
        disk[1].fill(102);
        ram[2].fill(102);
        disk[2].fill(95);
        assert_eq!(winner(&ram, &disk), 1);
        disk[2].fill(94);
        assert_eq!(winner(&ram, &disk), 2);
        ram[2].fill(103);
        assert_eq!(winner(&ram, &disk), 1);
    }
}
