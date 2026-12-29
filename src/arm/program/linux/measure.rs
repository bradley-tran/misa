//! Paired ARM Linux runs. Sample at the same PL011 exits used to
//! validate each command. Sleep and poweroff are checked outside timing.
use super::*;
use crate::{
    bench::host_info,
    linux::measure::{cache_summary, variants},
};

const PHASES: [&str; 2] = ["boot", "shell"];
const COLUMNS: &str = "blocks,idle_ticks,refills,faults,exceptions,timer_interrupts,timer_acks,uart_interrupts,rx_bytes,mmio,translations,whp_returns,code_bytes,code_flushes,l2_probes,l2_hits,l2_source_mismatches,l2_fetch_rejections";
type Counters = [u64; 18];
type Round = [[f64; PHASES.len()]; BACKENDS.len()];

fn counters(m: &mut Machine<'_>) -> Counters {
    let (bytes, flushes) = (m.vm.code_bytes, m.vm.cache.flushes);
    let c = context(&mut m.vm);
    let b = &c.board;
    [
        b.ticks - b.idle_ticks,
        b.idle_ticks,
        c.exec.refills.into(),
        c.exec.faults.into(),
        b.exceptions.into(),
        b.interrupts,
        b.acks.into(),
        b.uart_interrupts,
        b.rx_bytes,
        b.mmio,
        m.translations as u64,
        m.returns as u64,
        bytes as u64,
        flushes as u64,
        c.reuse.probes,
        c.reuse.hits,
        c.reuse.changed,
        c.reuse.denied,
    ]
}

// Compare the full register banks, CP15 and board (including pending
// IRQs and FIFO contents). Host addresses and translation scratch differ.
#[derive(PartialEq, Eq)]
struct Snapshot {
    key: u64,
    left: u32,
    cpu: State,
    sys: System,
    board: board::Board,
    refills: u32,
    faults: u32,
}

impl Snapshot {
    fn read(m: &mut Machine<'_>) -> Self {
        let c = context(&mut m.vm);
        Self {
            key: c.exec.key,
            left: c.exec.left,
            cpu: c.cpu,
            sys: c.sys,
            board: c.board,
            refills: c.exec.refills,
            faults: c.exec.faults,
        }
    }
}

struct Timing {
    ns: u64,
    delta: Counters,
}

#[derive(Default)]
pub(super) struct Meter {
    active: Option<(Instant, Counters)>,
    samples: Vec<Timing>,
    states: Vec<Snapshot>,
}

impl Meter {
    pub fn start(&mut self, m: &mut Machine<'_>) {
        let before = counters(m);
        self.active = Some((Instant::now(), before));
    }

    pub fn observe(&mut self, stage: &Stage, m: &mut Machine<'_>) {
        if !matches!(
            (self.samples.len(), stage),
            (0, Stage::Child) | (1, Stage::Sleep)
        ) {
            return;
        }
        let (start, before) = self.active.take().unwrap();
        let ns = start.elapsed().as_nanos() as u64;
        let now = counters(m);
        self.samples.push(Timing {
            ns,
            delta: std::array::from_fn(|i| now[i] - before[i]),
        });
        self.states.push(Snapshot::read(m));
        if *stage == Stage::Child {
            self.active = Some((Instant::now(), now));
        }
    }

    pub fn finish(&mut self, m: &mut Machine<'_>) -> Result<(), String> {
        if self.samples.len() != PHASES.len() || self.active.is_some() {
            return Err("incomplete ARM Linux measurements".into());
        }
        if context(&mut m.vm).board.undefined != 0 {
            return Err("undefined instruction during ARM benchmark".into());
        }
        self.states.push(Snapshot::read(m));
        Ok(())
    }

    fn compare(&self, other: &Self) -> Result<(), String> {
        for (i, phase) in ["boot", "shell", "shutdown"].iter().enumerate() {
            let (a, b) = (&self.states[i], &other.states[i]);
            if a != b {
                return Err(format!(
                    "guest state differs after {phase}: PC {:#x} vs {:#x}, ticks {} vs {}, board equal={}",
                    a.key,
                    b.key,
                    a.board.ticks,
                    b.board.ticks,
                    a.board == b.board
                ));
            }
        }
        Ok(())
    }
}

pub(super) fn run(kernel: &[u8], dtb: &[u8], quick: bool) -> Result<(), String> {
    if !quick && env!("MISA_PROFILE") != "release" {
        return Err("use a release build for ARM Linux measurements".into());
    }
    let rounds = if quick { 3 } else { 11 };
    let mut dir = Path::new("target/misa-bench/linux/arm/compare-cache").to_owned();
    if quick {
        dir.push("quick");
    }
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let info = host_info(
        rounds,
        quick,
        &format!(
            "arch = 'arm'\n            ram_mib = 128\n            compare_cache = $true\n            classic_code_bytes = {}\n            reuse_extra_bytes = {L2_SIZE}\n            reuse_code_bytes = {L2_CODE}",
            SHADOW - CODE_CACHE
        ),
    )?;
    fs::write(dir.join("host.json"), info).map_err(|e| e.to_string())?;
    let mut csv = fs::File::create(dir.join("samples.csv")).map_err(|e| e.to_string())?;
    writeln!(
        csv,
        "round,order,backend,variant,phase,elapsed_ns,{COLUMNS}"
    )
    .map_err(|e| e.to_string())?;
    let mut reuse = vec![Round::default(); rounds];
    let mut classic = vec![Round::default(); rounds];
    for round in 0..=rounds {
        for order in 0..BACKENDS.len() {
            let index = (order + round) % BACKENDS.len();
            let backend = BACKENDS[index];
            let path = dir
                .join("logs")
                .join(round.to_string())
                .join(backend.name());
            let mut first: Option<(Meter, Vec<u8>)> = None;
            for (pos, &cache) in variants(true, round, index).iter().enumerate() {
                let (name, times) = match cache {
                    CacheMode::Classic => ("classic", &mut classic),
                    CacheMode::Reuse => ("reuse", &mut reuse),
                };
                let logs = path.join(name);
                let label = format!("round {round} {} {name}", backend.name());
                let mut output = Output::default();
                run_one(backend, kernel, dtb, Mode::Bench, cache, &logs, &mut output)
                    .map_err(|e| format!("{label}: {e}"))?;
                let trial = output.meter;
                let serial = fs::read(logs.join("serial.log")).map_err(|e| e.to_string())?;
                if let Some((previous, transcript)) = &first {
                    previous
                        .compare(&trial)
                        .map_err(|e| format!("{label}: {e}"))?;
                    if *transcript != serial {
                        return Err(format!("{label}: ARM serial transcripts differ"));
                    }
                }
                if round != 0 {
                    let sequence = order * 2 + pos;
                    for (i, s) in trial.samples.iter().enumerate() {
                        times[round - 1][index][i] = s.ns as f64;
                        let mut row = format!(
                            "{round},{sequence},{},{name},{},{}",
                            backend.name(),
                            PHASES[i],
                            s.ns
                        );
                        for value in s.delta {
                            use std::fmt::Write;
                            write!(row, ",{value}").unwrap();
                        }
                        writeln!(csv, "{row}").map_err(|e| e.to_string())?;
                    }
                }
                first = Some((trial, serial));
            }
        }
    }
    let summary = cache_summary(&PHASES, &BACKENDS, &classic, &reuse);
    fs::write(dir.join("summary.csv"), summary).map_err(|e| e.to_string())?;
    println!("ARM Linux measurements in {}", dir.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compare_checks_banked_state_pending_devices_and_shutdown() {
        let trial = || Meter {
            states: (0..3)
                .map(|_| Snapshot {
                    key: ENTRY.into(),
                    left: 1,
                    cpu: State::default(),
                    sys: System::initial(),
                    board: super::super::tests::board(),
                    refills: 0,
                    faults: 0,
                })
                .collect(),
            ..Meter::default()
        };
        let a = trial();
        let mut b = trial();
        a.compare(&b).unwrap();
        b.states[0].sys.saved[3] = 0x10;
        assert!(a.compare(&b).unwrap_err().contains("boot"));
        b = trial();
        b.states[1].board.deadline = 123;
        assert!(a.compare(&b).unwrap_err().contains("shell"));
        b = trial();
        b.states[2].board.poweroff = 1;
        assert!(a.compare(&b).unwrap_err().contains("shutdown"));
    }
}
