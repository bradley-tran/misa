//! Boot and memory wall times on the public RV64 backends.
use super::*;
use crate::{
    bench::{host_info, stats::quartiles},
    sv39::System,
};
use std::fmt::Write as _;

const PHASES: [&str; 2] = ["boot", "memory"];
const COLUMNS: &str = "blocks,idle_ticks,refills,local_faults,upgrades,fallbacks,invalidations,cr3_reloads,translations,code_bytes,cache_flushes,whp_returns,timer_interrupts,external_interrupts,software_interrupts,uart_accesses,plic_accesses,block_mmio,reads,writes,read_bytes,written_bytes,flushes";
type Counts = [u64; 23];
type Round = [[u64; PHASES.len()]; Backend::ALL.len()];

#[derive(PartialEq)]
pub(super) struct State {
    pc: u64,
    x: [u64; 32],
    f: [u64; 32],
    fcsr: u32,
    reservation: u32,
    sys: System,
}

fn snapshot(board: &mut Board) -> (State, Counts) {
    let m = &mut board.machine;
    let c = m.ctx();
    let s = c.sys;
    let state = State {
        pc: c.exec.key,
        x: c.x,
        f: c.f,
        fcsr: c.fcsr,
        reservation: c.reservation,
        sys: s,
    };
    let d = &board.devices;
    let io = d.counts;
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
    ];
    (state, counts)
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
    pub samples: Vec<Sample>,
}

impl Meter {
    pub fn start(&mut self, board: &mut Board) {
        let (state, counts) = snapshot(board);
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
                let (state, after) = snapshot(board);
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

pub(super) fn run(boot: &Boot, seed: &mut fs::File, quick: bool) -> Result<(), String> {
    if !quick && env!("MISA_PROFILE") != "release" {
        return Err("use a release build for NetBSD measurements".into());
    }
    let rounds = if quick { 3 } else { 11 };
    let mut dir = Path::new("target/misa-bench/netbsd").to_owned();
    if quick {
        dir.push("quick");
    }
    let host = host_info(
        rounds,
        quick,
        "arch = 'rv64'
            guest = 'NetBSD 11.1 GENERIC64'
            ram_mib = 128
            disk_mib = 32
            memory_pages = 2048
            memory_passes = 256
            seed = '0x4d495341'
            checksum = 'ba250d9a'
            backends = @('shadow','tlb64','tlb256','tlb1024')",
    )?;
    let mut raw = format!("round,order,backend,phase,elapsed_ns,{COLUMNS}\n");
    let mut times = Vec::with_capacity(rounds);
    for n in 0..=rounds {
        let mut backends = Backend::ALL;
        backends.rotate_left(n % Backend::ALL.len());
        let logs = dir.join("logs").join(n.to_string());
        eprintln!("NetBSD round {n}/{rounds} (0 is warm-up)");
        let samples = round(boot, seed, Mode::Bench, &backends, &logs)
            .map_err(|e| format!("round {n}: {e} (see {})", logs.display()))?;
        if n == 0 {
            continue;
        }
        let mut row = Round::default();
        for (order, (b, pair)) in backends.iter().zip(samples).enumerate() {
            let index = (n + order) % Backend::ALL.len();
            for (p, sample) in pair.iter().enumerate() {
                row[index][p] = sample.ns;
                write!(raw, "{n},{order},{},{},{}", b.name(), PHASES[p], sample.ns).unwrap();
                for value in sample.delta {
                    write!(raw, ",{value}").unwrap();
                }
                raw.push('\n');
            }
        }
        times.push(row);
    }
    let (summary, comparison) = summarize(&times);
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
        rounds * Backend::ALL.len(),
        dir.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
