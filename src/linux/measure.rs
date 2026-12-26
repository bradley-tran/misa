//! Wall-clock timings at guest console boundaries. No console mirroring or
//! VM setup in the measured intervals. Collect counter deltas at the same exits.
use super::{
    Backend, Image, Mode,
    boot::trial,
    devices::Counts,
    session::{Session, Stage},
};
use crate::{
    bench::{host_info, stats::quartiles},
    machine::Machine,
};
use std::{fmt::Write as _, fs, io::Write, path::Path, time::Instant};

const PHASES: [&str; 4] = ["boot", "memory", "write", "read"];
const COLUMNS: &str = "blocks,idle_ticks,refills,faults,invalidations,translations,whp_returns,timer_interrupts,external_interrupts,mmio,reads,writes,read_bytes,written_bytes,flushes";
type Counters = [u64; 15];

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
    ]
}

pub(super) struct Sample {
    phase: &'static str,
    ns: u64,
    delta: Counters,
}

#[derive(Default)]
pub(super) struct Meter {
    active: Option<(Instant, Counters)>,
    pub samples: Vec<Sample>,
}

impl Meter {
    pub fn start(&mut self, vm: &mut Machine, io: Counts) {
        self.active = Some((Instant::now(), counters(vm, io)));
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
        let delta = std::array::from_fn(|i| now[i] - before[i]);
        if (phase == "write" && delta[13] < 1 << 20) || (phase == "read" && delta[12] < 1 << 20) {
            return Err(format!("{phase} did not transfer 1 MiB through virtio"));
        }
        self.samples.push(Sample { phase, ns, delta });
        Ok(())
    }
}

pub(super) fn run(image: &Image, seed: &Path, quick: bool) -> Result<(), String> {
    if !quick && env!("MISA_PROFILE") != "release" {
        return Err("use a release build for Linux measurements".into());
    }
    let rounds = if quick { 3 } else { 11 };
    let mut dir = Path::new("target/misa-bench/linux").to_owned();
    if quick {
        dir.push("quick");
    }
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let info = host_info(
        rounds,
        quick,
        "ram_mib = 128\n            disk_mib = 32\n            memory_pages = 2048\n            memory_passes = 256\n            file_bytes = 1048576",
    )?;
    fs::write(dir.join("host.json"), info).map_err(|e| e.to_string())?;
    let mut csv = fs::File::create(dir.join("samples.csv")).map_err(|e| e.to_string())?;
    writeln!(csv, "round,order,backend,phase,elapsed_ns,{COLUMNS}").map_err(|e| e.to_string())?;
    let mut times = vec![[[0f64; 4]; 4]; rounds];
    for round in 0..=rounds {
        for order in 0..Backend::ALL.len() {
            let index = (order + round) % Backend::ALL.len();
            let backend = Backend::ALL[index];
            let path = dir
                .join("logs")
                .join(round.to_string())
                .join(backend.name());
            let samples = trial(image, backend, &path, Mode::Bench, seed)
                .map_err(|e| format!("round {round} {}: {e}", backend.name()))?;
            if !samples.iter().map(|s| s.phase).eq(PHASES) {
                return Err("incomplete Linux measurements".into());
            }
            if round == 0 {
                continue;
            }
            for (phase, s) in samples.iter().enumerate() {
                times[round - 1][index][phase] = s.ns as f64;
                let mut row = format!("{round},{order},{},{},{}", backend.name(), s.phase, s.ns);
                for v in s.delta {
                    write!(row, ",{v}").unwrap();
                }
                writeln!(csv, "{row}").map_err(|e| e.to_string())?;
            }
        }
    }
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
    fs::write(dir.join("summary.csv"), summary).map_err(|e| e.to_string())?;
    println!("Linux measurements in {}", dir.display());
    Ok(())
}
