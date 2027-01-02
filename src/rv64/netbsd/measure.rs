//! Boot and memory wall times on the public RV64 backends.
use super::*;
use crate::{
    bench::{host_info, stats::quartiles},
    sv39::{Context, PagingStats, System},
};
use std::fmt::Write as _;

const PHASES: [&str; 2] = ["boot", "memory"];
const COLUMNS: &str = "blocks,idle_ticks,refills,local_faults,upgrades,fallbacks,invalidations,cr3_reloads,translations,code_bytes,cache_flushes,whp_returns,timer_interrupts,external_interrupts,software_interrupts,uart_accesses,plic_accesses,block_mmio,reads,writes,read_bytes,written_bytes,flushes,l2_probes,l2_hits,l2_changed,l2_denied,replacements,code_full,source_full";
type Counts = [u64; 30];
type Round = [[u64; PHASES.len()]; Backend::ALL.len()];
const CACHES: [Cache; 3] = [Cache::Classic, Cache::Large, Cache::Reuse];

#[derive(Clone, Copy)]
pub(super) struct Trial {
    pub backend: Backend,
    pub cache: Cache,
    pub compare: bool,
}

pub(super) fn schedule(backends: &[Backend], round: usize, compare: bool) -> Vec<Trial> {
    let mut trials = Vec::new();
    for i in 0..backends.len() {
        let index = (round + i) % backends.len();
        let backend = backends[index];
        let mut order = CACHES;
        order.rotate_left((round + index) % CACHES.len());
        let variants = if compare {
            &order[..]
        } else {
            &[DEFAULT_CACHE]
        };
        for &cache in variants {
            trials.push(Trial {
                backend,
                cache,
                compare,
            });
        }
    }
    trials
}

type Paging = (u32, u32, PagingStats);
pub(super) fn paging(c: &Context) -> Paging {
    (c.exec.refills, c.exec.faults, c.paging)
}

#[derive(PartialEq)]
pub(super) struct State {
    pc: u64,
    left: u32,
    devices: crate::rv64::board::devices::Devices,
    x: [u64; 32],
    f: [u64; 32],
    fcsr: u32,
    reservation: u32,
    sys: System,
}

fn snapshot(board: &mut Board) -> (State, Counts, Paging) {
    let m = &mut board.machine;
    let c = m.ctx();
    let s = c.sys;
    let state = State {
        pc: c.exec.key,
        left: c.exec.left,
        devices: board.devices.clone(),
        x: c.x,
        f: c.f,
        fcsr: c.fcsr,
        reservation: c.reservation,
        sys: s,
    };
    let d = &board.devices;
    let io = d.counts;
    let work = paging(c);
    let reuse = c.reuse;
    let counts = [
        s.time - s.idle_ticks,
        s.idle_ticks,
        c.exec.refills.into(),
        c.exec.faults.into(),
        c.paging.upgrades.into(),
        c.paging.fallbacks.into(),
        c.paging.invalidations.into(),
        c.paging.reloads.into(),
        m.translations as u64,
        m.vm.code_bytes as u64,
        m.vm.cache.flushes as u64,
        m.returns as u64,
        s.timer_interrupts,
        s.external_interrupts,
        s.software_interrupts,
        d.uart_accesses,
        d.plic_accesses,
        io.mmio,
        io.reads,
        io.writes,
        io.read_bytes,
        io.written_bytes,
        io.flushes,
        reuse.probes,
        reuse.hits,
        reuse.changed,
        reuse.denied,
        m.vm.cache.replacements as u64,
        (m.vm.cache.flushes - m.vm.cache.source_flushes) as u64,
        m.vm.cache.source_flushes as u64,
    ];
    (state, counts, work)
}

pub(super) struct Sample {
    ns: u64,
    delta: Counts,
}

fn deltas(before: Counts, after: Counts) -> Result<Counts, String> {
    let mut delta = Counts::default();
    for (i, d) in delta.iter_mut().enumerate() {
        *d = after[i]
            .checked_sub(before[i])
            .ok_or("benchmark counter decreased")?;
    }
    Ok(delta)
}

#[derive(Default)]
pub(super) struct Meter {
    active: Option<(Instant, Counts)>,
    pub boundaries: Vec<State>,
    pub paging: Vec<Paging>,
    pub samples: Vec<Sample>,
}

impl Meter {
    pub fn start(&mut self, board: &mut Board) {
        let (state, counts, work) = snapshot(board);
        self.paging.push(work);
        self.boundaries.push(state);
        self.active = Some((Instant::now(), counts));
    }

    pub fn observe(&mut self, board: &mut Board, stage: Stage) -> Result<(), String> {
        // The step counts complete marker lines. The prompt (0) ends boot,
        // "begin" (1) starts memory, and "end" (2) stops it before checksum.
        match stage {
            Stage::Workload(0 | 2) => {
                let (start, before) = self.active.take().ok_or("missing benchmark start")?;
                let ns = start.elapsed().as_nanos() as u64;
                let (state, after, work) = snapshot(board);
                self.paging.push(work);
                self.boundaries.push(state);
                self.samples.push(Sample {
                    ns,
                    delta: deltas(before, after)?,
                });
            }
            Stage::Workload(1) => self.start(board),
            _ => {}
        }
        Ok(())
    }
}

fn summarize(times: &[Round]) -> (String, String) {
    let mut summary = String::from(
        "phase,backend,rounds,q1_ns,median_ns,q3_ns,paired_q1_ns,paired_median_ns,paired_q3_ns,wins\n",
    );
    let mut comparison = format!(
        "# NetBSD boot and memory\n\nMedian milliseconds over {} measured rounds. One checked warm-up round is excluded. Paired differences in the CSV are backend time minus shadow time within each round. Negative differences favor the backend.\n\n| Phase | Shadow | TLB64 | TLB256 | TLB1024 |\n|---|---:|---:|---:|---:|\n",
        times.len()
    );
    for (p, phase) in PHASES.iter().enumerate() {
        write!(comparison, "| {phase} |").unwrap();
        for (i, b) in Backend::ALL.iter().enumerate() {
            let q = quartiles(times.iter().map(|r| r[i][p] as f64));
            let paired = times.iter().map(|r| r[i][p] as f64 - r[0][p] as f64);
            let wins = paired.clone().filter(|d| *d < 0.).count();
            let diff = quartiles(paired);
            writeln!(
                summary,
                "{phase},{},{},{},{},{},{},{},{},{wins}",
                b.name(),
                times.len(),
                q.low,
                q.median,
                q.high,
                diff.low,
                diff.median,
                diff.high
            )
            .unwrap();
            write!(comparison, " {:.3} |", q.median / 1e6).unwrap();
        }
        comparison.push('\n');
    }
    (summary, comparison)
}

type CacheRound = [Round; CACHES.len()];

fn meets_target([classic, large, reuse]: [f64; 3]) -> bool {
    reuse * 5. <= classic * 4. && reuse < large
}

fn compare_summary(times: &[CacheRound], quick: bool) -> (String, String) {
    let mut summary = String::from(
        "phase,backend,control,candidate,rounds,control_q1_ns,control_median_ns,control_q3_ns,candidate_q1_ns,candidate_median_ns,candidate_q3_ns,paired_q1_ns,paired_median_ns,paired_q3_ns,wins,reduction_pct\n",
    );
    let mut comparison = format!(
        "# NetBSD translation cache\n\nMedian milliseconds over {} measured rounds. One checked warm-up round is excluded. Paired differences are candidate minus control within a round. Reductions compare medians.\n\n| Phase | Backend | Classic | Large | Reuse | Reduction from classic | Reduction from large |\n|---|---|---:|---:|---:|---:|---:|\n",
        times.len()
    );
    let mut qualified = true;
    for (p, phase) in PHASES.iter().enumerate() {
        for (b, backend) in Backend::ALL.iter().enumerate() {
            let name = backend.name();
            let q = std::array::from_fn::<_, 3, _>(|i| {
                quartiles(times.iter().map(|r| r[i][b][p] as f64))
            });
            let reduction = |i: usize, j: usize| 100. * (1. - q[j].median / q[i].median);
            for (i, j) in [(0, 1), (0, 2), (1, 2)] {
                let paired = times.iter().map(|r| r[j][b][p] as f64 - r[i][b][p] as f64);
                let wins = paired.clone().filter(|d| *d < 0.).count();
                let diff = quartiles(paired);
                writeln!(
                    summary,
                    "{phase},{name},{},{},{},{},{},{},{},{},{},{},{},{},{wins},{:.4}",
                    CACHES[i].name(),
                    CACHES[j].name(),
                    times.len(),
                    q[i].low,
                    q[i].median,
                    q[i].high,
                    q[j].low,
                    q[j].median,
                    q[j].high,
                    diff.low,
                    diff.median,
                    diff.high,
                    reduction(i, j)
                )
                .unwrap();
            }
            let medians = q.map(|s| s.median);
            if p == 0 {
                qualified &= meets_target(medians);
            }
            let [classic, large, reuse] = medians.map(|ns| ns / 1e6);
            writeln!(
                comparison,
                "| {phase} | {name} | {classic:.3} | {large:.3} | {reuse:.3} | {:.2}% | {:.2}% |",
                reduction(0, 2),
                reduction(1, 2)
            )
            .unwrap();
        }
    }
    comparison.push_str(if quick {
        "\nQuick check only. The full comparison determines the release default.\n"
    } else if qualified {
        "\nReuse met both boot targets on all four backends. Enable reuse for NetBSD disk sessions.\n"
    } else {
        "\nReuse missed at least one boot target. Keep classic for NetBSD disk sessions.\n"
    });
    (summary, comparison)
}

pub(super) fn run(
    boot: &Boot,
    source: &mut disk::Source,
    quick: bool,
    compare: bool,
) -> Result<(), String> {
    if !quick && env!("MISA_PROFILE") != "release" {
        return Err("use a release build for NetBSD measurements".into());
    }
    let rounds = if quick { 3 } else { 11 };
    let mut dir = Path::new("target/misa-bench/netbsd").to_owned();
    if compare {
        dir.push("compare-cache");
    }
    if quick {
        dir.push("quick");
    }
    let modes = if compare {
        "'classic','large','reuse'".to_owned()
    } else {
        format!("'{}'", DEFAULT_CACHE.name())
    };
    let host = host_info(
        rounds,
        quick,
        &format!(
            "arch = 'rv64'
            guest = 'NetBSD 11.1 GENERIC64'
            caches = @({modes})
            l1_slots = {}
            enlarged_extra_bytes = {}
            enlarged_code_bytes = {}
            l2_slots = {}
            snapshot_bytes = {}
            ram_mib = 128
            disk_mib = 32
            memory_pages = 2048
            memory_passes = 256
            seed = '0x4d495341'
            checksum = 'ba250d9a'
            backends = @('shadow','tlb64','tlb256','tlb1024')",
            crate::abi::DISPATCH_SLOTS,
            crate::abi::L2_SIZE,
            crate::abi::L2_CODE,
            crate::abi::L2_SLOTS,
            crate::abi::L2_SOURCE
        ),
    )?;
    let variant = if compare { "cache," } else { "" };
    let mut raw = format!("round,order,backend,{variant}phase,elapsed_ns,{COLUMNS}\n");
    let mut times = Vec::with_capacity(rounds);
    for n in 0..=rounds {
        let trials = schedule(&Backend::ALL, n, compare);
        let logs = dir.join("logs").join(n.to_string());
        eprintln!("NetBSD round {n}/{rounds} (0 is warm-up)");
        let samples = round(boot, source, Mode::Bench, &trials, &logs)
            .map_err(|e| format!("round {n}: {e} (see {})", logs.display()))?;
        if n == 0 {
            continue;
        }
        let mut row = CacheRound::default();
        for (order, (trial, pair)) in trials.iter().zip(samples).enumerate() {
            let index = Backend::ALL
                .iter()
                .position(|&b| b == trial.backend)
                .unwrap();
            let variant = CACHES.iter().position(|&c| c == trial.cache).unwrap();
            for (p, sample) in pair.iter().enumerate() {
                row[variant][index][p] = sample.ns;
                write!(raw, "{n},{order},{},", trial.backend.name()).unwrap();
                if compare {
                    write!(raw, "{},", trial.cache.name()).unwrap();
                }
                write!(raw, "{},{}", PHASES[p], sample.ns).unwrap();
                for value in sample.delta {
                    write!(raw, ",{value}").unwrap();
                }
                raw.push('\n');
            }
        }
        times.push(row);
    }
    let (summary, comparison) = if compare {
        compare_summary(&times, quick)
    } else {
        let variant = CACHES.iter().position(|&c| c == DEFAULT_CACHE).unwrap();
        summarize(&times.iter().map(|r| r[variant]).collect::<Vec<_>>())
    };
    for (name, bytes) in [
        ("host.json", host.as_slice()),
        ("samples.csv", raw.as_bytes()),
        ("summary.csv", summary.as_bytes()),
        ("comparison.md", comparison.as_bytes()),
    ] {
        fs::write(dir.join(name), bytes).map_err(|e| format!("{name}: {e}"))?;
    }
    println!(
        "{comparison}\nVerified {} measured trials in {}",
        rounds * Backend::ALL.len() * if compare { CACHES.len() } else { 1 },
        dir.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_backend_runs_adjacent_variants_in_rotating_order() {
        for n in 0..12 {
            let baseline = schedule(&Backend::ALL, n, false);
            let trials = schedule(&Backend::ALL, n, true);
            assert_eq!((baseline.len(), trials.len()), (4, 12));
            for (i, group) in trials.as_chunks::<3>().0.iter().enumerate() {
                let b = (n + i) % 4;
                assert_eq!(baseline[i].backend, Backend::ALL[b]);
                assert_eq!(baseline[i].cache, DEFAULT_CACHE);
                for (j, trial) in group.iter().enumerate() {
                    assert_eq!(trial.backend, Backend::ALL[b]);
                    assert_eq!(trial.cache, CACHES[(n + b + j) % 3]);
                }
            }
        }
    }

    #[test]
    fn compare_with_both_controls_in_the_same_round_and_gate_only_full_boot() {
        let mut data = [CacheRound::default(); 3];
        for (r, (a, b, c)) in data
            .iter_mut()
            .zip([(100, 110, 90), (120, 81, 80), (90, 70, 60)])
        {
            for (i, ns) in [a, b, c].into_iter().enumerate() {
                r[i] = [[ns, 100 + i as u64]; 4];
            }
        }
        let (csv, report) = compare_summary(&data, false);
        assert_eq!(csv.lines().count(), 25);
        assert!(
            csv.contains("boot,shadow,classic,reuse,3,95,100,110,70,80,85,-35,-30,-20,3,20.0000\n")
        );
        assert!(
            csv.contains(
                "boot,tlb1024,large,reuse,3,75.5,81,95.5,70,80,85,-15,-10,-5.5,3,1.2346\n"
            )
        );
        assert!(report.contains("Enable reuse"));
        assert!(compare_summary(&data, true).1.contains("Quick check only"));
        data[1][1][3][0] = 80;
        assert!(compare_summary(&data, false).1.contains("Keep classic"));
        assert!(!meets_target([100., 85., 81.]));
    }

    #[test]
    fn counter_deltas_follow_csv_column_order() {
        let before = std::array::from_fn(|i| 100 + i as u64);
        let after = std::array::from_fn(|i| 100 + 2 * i as u64);
        let delta = deltas(before, after).unwrap();
        assert_eq!(delta.len(), COLUMNS.split(',').count());
        assert_eq!(delta, std::array::from_fn(|i| i as u64));
        assert!(deltas(after, before).is_err());
    }

    #[test]
    fn differences_pair_each_backend_with_shadow_in_the_same_round() {
        let mut times = [Round::default(); 3];
        for (r, (shadow, tlb)) in times.iter_mut().zip([(10, 50), (40, 20), (90, 80)]) {
            r[0] = [shadow, 100];
            r[1] = [tlb, 101];
        }
        let (csv, _) = summarize(&times);
        assert!(csv.contains("boot,tlb64,3,35,50,65,-15,-10,15,2\n"));
        assert!(csv.contains("memory,tlb64,3,101,101,101,1,1,1,0\n"));
    }
}
