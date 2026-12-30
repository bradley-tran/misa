//! Wall-clock timings at guest console boundaries. No console mirroring or
//! VM setup in the measured intervals. Collect counter deltas at the same exits.
use super::{
    Backend, Image, Mode,
    boot::trial,
    session::{Session, Stage},
    whp_bench,
};
use crate::{
    abi::{CacheMode, Cpu, GuestState, L2_SIZE},
    bench::{host_info, stats::quartiles},
    devices::Counts,
    machine::Machine,
};
use std::{fmt::Write as _, fs, io::Write, path::Path, time::Instant};

const PHASES: [&str; 4] = ["boot", "memory", "write", "read"];
const COLUMNS: &str = "blocks,idle_ticks,refills,faults,invalidations,translations,whp_returns,timer_interrupts,external_interrupts,mmio,reads,writes,read_bytes,written_bytes,flushes,code_bytes,code_flushes,l2_probes,l2_hits,l2_source_mismatches,l2_fetch_rejections";
type Counters = [u64; 24];
type Round = [[f64; PHASES.len()]; Backend::ALL.len()];

fn counters(vm: &mut Machine, io: Counts) -> Counters {
    let c = *vm.cpu();
    [
        c.time - c.idle_ticks,
        c.idle_ticks,
        c.refills.into(),
        c.faults.into(),
        c.invalidations.into(),
        vm.translations as u64,
        vm.whp_returns() as u64,
        c.timer_interrupts,
        c.external_interrupts,
        io.mmio,
        io.reads,
        io.writes,
        io.read_bytes,
        io.written_bytes,
        io.flushes,
        vm.code_bytes() as u64,
        vm.code_flushes() as u64,
        c.reuse.probes,
        c.reuse.hits,
        c.reuse.changed,
        c.reuse.denied,
        c.page_faults[0],
        c.page_faults[1],
        c.page_faults[2],
    ]
}

pub(super) struct Sample {
    phase: &'static str,
    ns: u64,
    delta: Counters,
    end: Cpu,
}

#[derive(Default)]
pub(super) struct Meter {
    pub profile: whp_bench::Profile,
    states: Vec<(GuestState, Counters, Counts)>,
    active: Option<(Instant, Counters)>,
    samples: Vec<Sample>,
}

impl Meter {
    pub fn checkpoint(&mut self, vm: &mut Machine, io: Counts) {
        if self.profile.sampling.is_some() {
            self.states
                .push((vm.cpu().guest_state(), counters(vm, io), io));
        }
    }

    pub fn start(&mut self, vm: &mut Machine, io: Counts) {
        self.checkpoint(vm, io);
        self.active = Some((self.profile.start(vm.partition(), false), counters(vm, io)));
    }

    pub fn observe(
        &mut self,
        session: &Session,
        vm: &mut Machine,
        io: Counts,
    ) -> Result<(), String> {
        if session.stage != Stage::Workload {
            return Ok(());
        }
        let phase = match (session.second, session.benchmark_step) {
            (false, 0) => "boot",
            (_, 1) | (false, 4) => {
                self.start(vm, io);
                return Ok(());
            }
            (false, 2) => "memory",
            (false, 5) => "write",
            (true, 2) => "read",
            _ => return Ok(()),
        };
        let (start, before) = self.active.take().ok_or("missing benchmark start")?;
        let ns = start.elapsed().as_nanos() as u64;
        let now = counters(vm, io);
        let delta: Counters = std::array::from_fn(|i| now[i] - before[i]);
        self.profile.stop(vm.partition(), phase, ns, &delta);
        self.checkpoint(vm, io);
        if (phase == "write" && delta[13] < 1 << 20) || (phase == "read" && delta[12] < 1 << 20) {
            return Err(format!("{phase} did not transfer 1 MiB through virtio"));
        }
        self.samples.push(Sample {
            phase,
            ns,
            delta,
            end: *vm.cpu(),
        });
        Ok(())
    }
}

pub(crate) fn variants(compare: bool, round: usize, backend: usize) -> &'static [CacheMode] {
    use CacheMode::*;
    if !compare {
        &[Reuse]
    } else if (round + backend).is_multiple_of(2) {
        &[Classic, Reuse]
    } else {
        &[Reuse, Classic]
    }
}

fn check_pair(first: &[Sample], second: &[Sample]) -> Result<(), String> {
    for (a, b) in first.iter().zip(second) {
        if a.end.guest_state() != b.end.guest_state() {
            return Err(format!(
                "guest state differs after {}: {:?} vs {:?}",
                a.phase,
                a.end.guest_state(),
                b.end.guest_state()
            ));
        }
        // Skip translation/exit counts and the new code-cache statistics.
        for i in (0..5).chain(7..15) {
            if a.delta[i] != b.delta[i] {
                return Err(format!(
                    "{} {} differs: {} vs {}",
                    a.phase,
                    COLUMNS.split(',').nth(i).unwrap(),
                    a.delta[i],
                    b.delta[i]
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn run(
    image: &Image,
    seed: &Path,
    quick: bool,
    compare: bool,
    whp: bool,
) -> Result<(), String> {
    if !quick && env!("MISA_PROFILE") != "release" {
        return Err("use a release build for Linux measurements".into());
    }
    if whp {
        return whp_bench::run(
            whp_bench::Workload::Rv32Disk,
            quick,
            &Backend::ALL,
            &PHASES,
            &format!(
                "{COLUMNS},guest_instruction_page_faults,guest_load_page_faults,guest_store_page_faults"
            ),
            |backend, logs, config| {
                let meter = trial(image, backend, logs, Mode::Bench, seed, config)?;
                Ok((meter.profile, meter.states))
            },
        );
    }
    let rounds = if quick { 3 } else { 11 };
    let mut dir = Path::new("target/misa-bench/linux").to_owned();
    if compare {
        dir.push("compare-cache");
    }
    if quick {
        dir.push("quick");
    }
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let info = host_info(
        rounds,
        quick,
        &format!(
            "ram_mib = 128\n            disk_mib = 32\n            memory_pages = 2048\n            memory_passes = 256\n            file_bytes = 1048576\n            compare_cache = ${compare}\n            reuse_extra_bytes = {L2_SIZE}"
        ),
    )?;
    fs::write(dir.join("host.json"), info).map_err(|e| e.to_string())?;
    let mut csv = fs::File::create(dir.join("samples.csv")).map_err(|e| e.to_string())?;
    let extra = if compare { "variant," } else { "" };
    writeln!(csv, "round,order,backend,{extra}phase,elapsed_ns,{COLUMNS}")
        .map_err(|e| e.to_string())?;
    let mut reuse = vec![Round::default(); rounds];
    let mut classic = vec![Round::default(); rounds];
    for round in 0..=rounds {
        for order in 0..Backend::ALL.len() {
            let index = (order + round) % Backend::ALL.len();
            let backend = Backend::ALL[index];
            let path = dir
                .join("logs")
                .join(round.to_string())
                .join(backend.name());
            let mut first: Option<Vec<Sample>> = None;
            let modes = variants(compare, round, index);
            for (pos, &cache) in modes.iter().enumerate() {
                let (name, times) = match cache {
                    CacheMode::Classic => ("classic", &mut classic),
                    CacheMode::Reuse => ("reuse", &mut reuse),
                    CacheMode::ArmDisk => unreachable!("ARM-only cache"),
                };
                let logs = if compare {
                    path.join(name)
                } else {
                    path.clone()
                };
                let samples = trial(image, backend, &logs, Mode::Bench, seed, cache.into())
                    .map_err(|e| format!("round {round} {} {name}: {e}", backend.name()))?
                    .samples;
                if !samples.iter().map(|s| s.phase).eq(PHASES) {
                    return Err("incomplete Linux measurements".into());
                }
                if let Some(previous) = &first {
                    check_pair(previous, &samples)
                        .map_err(|e| format!("round {round} {}: {e}", backend.name()))?;
                }
                if round != 0 {
                    let sequence = order * modes.len() + pos;
                    for (phase, s) in samples.iter().enumerate() {
                        times[round - 1][index][phase] = s.ns as f64;
                        let mut row = format!("{round},{sequence},{}", backend.name());
                        if compare {
                            write!(row, ",{name}").unwrap();
                        }
                        write!(row, ",{},{}", s.phase, s.ns).unwrap();
                        for v in &s.delta[..COLUMNS.split(',').count()] {
                            write!(row, ",{v}").unwrap();
                        }
                        writeln!(csv, "{row}").map_err(|e| e.to_string())?;
                    }
                }
                first = Some(samples);
            }
        }
    }
    let summary = if compare {
        cache_summary(
            &PHASES,
            &Backend::ALL,
            ["classic", "reuse"],
            &classic,
            &reuse,
        )
    } else {
        backend_summary(&reuse)
    };
    fs::write(dir.join("summary.csv"), summary).map_err(|e| e.to_string())?;
    println!("Linux measurements in {}", dir.display());
    Ok(())
}

fn backend_summary(times: &[Round]) -> String {
    let mut summary = String::from(
        "phase,backend,q1_ns,median_ns,q3_ns,paired_q1_ns,paired_median_ns,paired_q3_ns\n",
    );
    for (i, phase) in PHASES.iter().enumerate() {
        for (j, b) in Backend::ALL.iter().enumerate() {
            let q = quartiles(times.iter().map(|r| r[j][i]));
            let d = quartiles(times.iter().map(|r| r[0][i] - r[j][i]));
            writeln!(
                summary,
                "{phase},{},{},{},{},{},{},{}",
                b.name(),
                q.low,
                q.median,
                q.high,
                d.low,
                d.median,
                d.high
            )
            .unwrap();
            println!("{phase:7} {:7} {:10.3} ms", b.name(), q.median / 1e6);
        }
    }
    summary
}

pub(crate) fn cache_summary<const P: usize, const B: usize>(
    phases: &[&str; P],
    backends: &[Backend; B],
    [control, candidate]: [&str; 2],
    first: &[[[f64; P]; B]],
    second: &[[[f64; P]; B]],
) -> String {
    let mut summary = format!(
        "phase,backend,{control}_q1_ns,{control}_median_ns,{control}_q3_ns,{candidate}_q1_ns,{candidate}_median_ns,{candidate}_q3_ns,paired_q1_ns,paired_median_ns,paired_q3_ns,reduction_pct\n",
    );
    for (i, phase) in phases.iter().enumerate() {
        for (j, backend) in backends.iter().enumerate() {
            let a = quartiles(first.iter().map(|r| r[j][i]));
            let b = quartiles(second.iter().map(|r| r[j][i]));
            let d = quartiles(second.iter().zip(first).map(|(b, a)| b[j][i] - a[j][i]));
            let reduction = 100. * (1. - b.median / a.median);
            writeln!(
                summary,
                "{phase},{},{},{},{},{},{},{},{},{},{},{reduction:.4}",
                backend.name(),
                a.low,
                a.median,
                a.high,
                b.low,
                b.median,
                b.high,
                d.low,
                d.median,
                d.high
            )
            .unwrap();
            println!(
                "{phase:7} {:7} {:10.3} -> {:10.3} ms ({reduction:.2}% reduction)",
                backend.name(),
                a.median / 1e6,
                b.median / 1e6
            );
        }
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_variants_run_first_on_each_backend() {
        use CacheMode::*;
        for i in 0..Backend::ALL.len() {
            assert_eq!(variants(false, 1, i), [Reuse]);
            for round in 0..11 {
                let pair = variants(true, round, i);
                assert!(pair.contains(&Reuse) && pair.contains(&Classic));
                assert_eq!(variants(true, round + 1, i), [pair[1], pair[0]]);
            }
        }
    }

    #[test]
    fn paired_deltas_use_same_round_and_reduction_uses_medians() {
        let rounds = |values: [f64; 3]| values.map(|n| [[n; 4]; 4]);
        let classic = rounds([100., 120., 90.]);
        let reuse = rounds([85., 80., 60.]);
        let csv = cache_summary(
            &PHASES,
            &Backend::ALL,
            ["classic", "reuse"],
            &classic,
            &reuse,
        );
        assert_eq!(csv.lines().count(), 17);
        assert_eq!(
            csv.lines().nth(1),
            Some("boot,shadow,95,100,110,70,80,82.5,-35,-30,-22.5,20.0000")
        );
    }

    #[test]
    fn paired_trials_allow_cache_differences_but_check_guest_work() {
        let sample = || Sample {
            phase: "boot",
            ns: 1,
            delta: Counters::default(),
            end: Cpu::default(),
        };
        let a = [sample()];
        let mut b = [sample()];
        b[0].delta[5] = 50;
        b[0].delta[18] = 1;
        b[0].end.reuse.hits = 1;
        check_pair(&a, &b).unwrap();
        b[0].delta[0] = 1;
        assert!(check_pair(&a, &b).unwrap_err().contains("blocks"));
        b[0].delta[0] = 0;
        b[0].end.x[1] = 1;
        assert!(check_pair(&a, &b).unwrap_err().contains("guest state"));
    }
}
