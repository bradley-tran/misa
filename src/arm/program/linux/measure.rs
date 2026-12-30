//! Timings and paired correctness checks at validated PL011 boundaries.
use super::*;
use crate::{
    bench::{host_info, stats::quartiles},
    linux::measure::cache_summary,
};
use devices::{Block, Counts};

const RAM_PHASES: [&str; 2] = ["boot", "shell"];
const DISK_PHASES: [&str; 5] = ["boot", "write", "boot2", "read", "session"];
const COLUMNS: &str = "blocks,idle_ticks,refills,faults,exceptions,timer_interrupts,timer_acks,uart_interrupts,rx_bytes,mmio,translations,whp_returns,code_bytes,code_flushes,l2_probes,l2_hits,l2_source_mismatches,l2_fetch_rejections";
const DISK_COLUMNS: &str = "block_interrupts,block_mmio,reads,writes,read_bytes,written_bytes,flushes,io_errors,replacements,code_full,source_full";
const FILE_BYTES: u64 = 1 << 20;
type Counters = [u64; 31];
type Round<const P: usize> = [[f64; P]; BACKENDS.len()];

fn check_io(phase: &str, before: Counts, after: Counts) -> Result<(), String> {
    if (phase == "write" && after.written_bytes - before.written_bytes < FILE_BYTES)
        || (phase == "read" && after.read_bytes - before.read_bytes < FILE_BYTES)
    {
        return Err(format!("{phase} did not transfer 1 MiB through virtio"));
    }
    if phase == "write" && after.flushes == before.flushes {
        return Err("missing virtio flush during ARM fsync".into());
    }
    Ok(())
}

fn counters(m: &mut Machine<'_>, io: Counts) -> Counters {
    let (bytes, flushes) = (m.vm.code_bytes, m.vm.cache.flushes);
    let source_full = m.vm.cache.source_flushes;
    let replacements = m.vm.cache.replacements;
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
        b.block_interrupts,
        io.mmio,
        io.reads,
        io.writes,
        io.read_bytes,
        io.written_bytes,
        io.flushes,
        io.errors,
        replacements as u64,
        (flushes - source_full) as u64,
        source_full as u64,
        b.prefetch_aborts,
        b.data_aborts,
    ]
}

// Translation statistics and host addresses can differ. Compare the full
// register banks, CP15, board, pending interrupts and host virtio state.
#[derive(PartialEq, Eq)]
struct Snapshot {
    key: u64,
    left: u32,
    cpu: State,
    sys: System,
    board: board::Board,
    refills: u32,
    faults: u32,
    io: Counts,
    block: Block,
}

impl Snapshot {
    fn read(m: &mut Machine<'_>, io: Counts, block: &Block) -> Self {
        let c = context(&mut m.vm);
        Self {
            key: c.exec.key,
            left: c.exec.left,
            cpu: c.cpu,
            sys: c.sys,
            board: c.board,
            refills: c.exec.refills,
            faults: c.exec.faults,
            io,
            block: block.clone(),
        }
    }
}

struct Timing {
    phase: &'static str,
    ns: u64,
    delta: Counters,
}

#[derive(Default)]
pub(super) struct Meter {
    pub profile: whp_bench::Profile,
    active: Option<(Instant, Counters, Counts)>,
    samples: Vec<Timing>,
    states: Vec<(&'static str, Snapshot)>,
    session_start: Option<Instant>,
    total: Counters,
}

impl Meter {
    pub fn start_session(&mut self) {
        self.session_start = Some(Instant::now());
    }

    pub fn end_session(&mut self) {
        // The exclusive private copy was acquired before the first partition.
        // Both disk flushes and clean-superblock checks are inside this time.
        let ns = self.session_start.take().unwrap().elapsed().as_nanos() as u64;
        self.profile.session(ns, &self.total);
        self.samples.push(Timing {
            phase: "session",
            ns,
            delta: self.total,
        });
    }

    pub fn start(&mut self, m: &mut Machine<'_>, io: Counts, disk_boot: bool) {
        let before = counters(m, io);
        self.active = Some((self.profile.start(m.vm.partition(), disk_boot), before, io));
    }

    pub fn observe(
        &mut self,
        s: &Session,
        m: &mut Machine<'_>,
        io: Counts,
        block: &Block,
    ) -> Result<(), String> {
        // An unrelated event (including another UART drain) may arrive
        // while the session is still on the same step. Sample each edge once.
        let phase = match (self.samples.len(), &s.stage, s.benchmark_step) {
            (0, Stage::Child | Stage::Workload, 0) => "boot",
            (1, Stage::Sleep, _) => "shell",
            (2, Stage::Workload, 0) => "boot2",
            (1 | 3, Stage::Workload, 1) if self.active.is_none() => {
                let name = if s.second {
                    "read begin"
                } else {
                    "write begin"
                };
                self.states.push((name, Snapshot::read(m, io, block)));
                self.start(m, io, false);
                return Ok(());
            }
            (1, Stage::Workload, 2) => "write",
            (3, Stage::Workload, 2) => "read",
            _ => return Ok(()),
        };
        let (start, before, old_io) = self.active.take().ok_or("missing ARM benchmark start")?;
        let ns = start.elapsed().as_nanos() as u64;
        let now = counters(m, io);
        let delta: Counters = std::array::from_fn(|i| now[i] - before[i]);
        self.profile.stop(m.vm.partition(), phase, ns, &delta);
        check_io(phase, old_io, io)?;
        self.samples.push(Timing { phase, ns, delta });
        self.states.push((phase, Snapshot::read(m, io, block)));
        if s.stage == Stage::Child {
            self.active = Some((self.profile.start(m.vm.partition(), false), now, io));
        }
        Ok(())
    }

    pub fn finish(
        &mut self,
        s: &Session,
        m: &mut Machine<'_>,
        io: Counts,
        block: &Block,
    ) -> Result<(), String> {
        let reboot = s.disk && !s.second;
        let expected = if s.second { 4 } else { 2 };
        if self.samples.len() != expected
            || self.active.is_some()
            || reboot != (s.stage == Stage::Reboot)
        {
            return Err("incomplete ARM Linux measurements".into());
        }
        if context(&mut m.vm).board.undefined != 0 {
            return Err("undefined instruction during ARM benchmark".into());
        }
        let name = if reboot { "reboot" } else { "shutdown" };
        self.profile.finish_boot(m.vm.partition());
        self.states.push((name, Snapshot::read(m, io, block)));
        // Per-boot counters restart from zero, including the translation cache.
        for (total, n) in self.total.iter_mut().zip(counters(m, io)) {
            *total += n;
        }
        Ok(())
    }

    fn compare(&self, other: &Self) -> Result<(), String> {
        if self.states.len() != other.states.len() {
            return Err("different number of ARM benchmark checkpoints".into());
        }
        for ((phase, a), (other_phase, b)) in self.states.iter().zip(&other.states) {
            if phase != other_phase || a != b {
                return Err(format!(
                    "guest state differs after {phase}: PC {:#x} vs {:#x}, ticks {} vs {}, board equal={}, disk equal={}",
                    a.key,
                    b.key,
                    a.board.ticks,
                    b.board.ticks,
                    a.board == b.board,
                    a.io == b.io && a.block == b.block
                ));
            }
        }
        Ok(())
    }
}

pub(super) fn run(
    kernel: &[u8],
    dtb: &[u8],
    quick: bool,
    seed: Option<&Path>,
    compare_whp: bool,
) -> Result<(), String> {
    if !quick && env!("MISA_PROFILE") != "release" {
        return Err("use a release build for ARM Linux measurements".into());
    }
    if compare_whp {
        let (name, phases) = if seed.is_some() {
            (whp_bench::Workload::ArmDisk, DISK_PHASES.as_slice())
        } else {
            (whp_bench::Workload::ArmRam, RAM_PHASES.as_slice())
        };
        return whp_bench::run(
            name,
            quick,
            &BACKENDS,
            phases,
            &format!("{COLUMNS},{DISK_COLUMNS},guest_prefetch_aborts,guest_data_aborts"),
            |backend, logs, config| {
                let result = trial(backend, kernel, dtb, Mode::Bench, logs, seed, config)?;
                Ok((result.profile, result.states))
            },
        );
    }
    if seed.is_some() {
        paired(
            kernel,
            dtb,
            quick,
            seed,
            DISK_PHASES,
            ["baseline", "optimized"],
            [CacheMode::Reuse, CacheMode::ArmDisk],
        )
    } else {
        paired(
            kernel,
            dtb,
            quick,
            seed,
            RAM_PHASES,
            ["classic", "reuse"],
            [CacheMode::Classic, CacheMode::Reuse],
        )
    }
}

fn start_report(
    dir: &Path,
    disk: bool,
    rounds: usize,
    quick: bool,
) -> Result<(fs::File, usize), String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let details = if disk {
        let l = CacheLayout::ARM_DISK;
        format!(
            "disk_mib = 32\n            file_bytes = {FILE_BYTES}\n            cold_reboot = $true\n            baseline_extra_bytes = {L2_SIZE}\n            optimized_extra_bytes = {}\n            optimized_ways = {}\n            optimized_source_bytes = {}\n            optimized_code_bytes = {}",
            l.size(),
            l.ways,
            l.source,
            l.code
        )
    } else {
        format!(
            "compare_cache = $true\n            classic_code_bytes = {}\n            reuse_extra_bytes = {L2_SIZE}\n            reuse_code_bytes = {L2_CODE}",
            SHADOW - CODE_CACHE
        )
    };
    let info = host_info(
        rounds,
        quick,
        &format!("arch = 'arm'\n            ram_mib = 128\n            {details}"),
    )?;
    fs::write(dir.join("host.json"), info).map_err(|e| e.to_string())?;
    let mut csv = fs::File::create(dir.join("samples.csv")).map_err(|e| e.to_string())?;
    let columns = if disk {
        format!("{COLUMNS},{DISK_COLUMNS}")
    } else {
        COLUMNS.to_owned()
    };
    let n = columns.split(',').count();
    writeln!(
        csv,
        "round,order,backend,variant,phase,elapsed_ns,{columns}"
    )
    .map_err(|e| e.to_string())?;
    Ok((csv, n))
}

fn paired<const P: usize>(
    kernel: &[u8],
    dtb: &[u8],
    quick: bool,
    seed: Option<&Path>,
    phases: [&str; P],
    names: [&str; 2],
    modes: [CacheMode; 2],
) -> Result<(), String> {
    let disk = seed.is_some();
    let rounds = if quick { 3 } else { 11 };
    let mut dir =
        Path::new("target/misa-bench/linux/arm").join(if disk { "disk" } else { "compare-cache" });
    if quick {
        dir.push("quick");
    }
    let (mut csv, columns) = start_report(&dir, disk, rounds, quick)?;
    let mut times: [Vec<Round<P>>; 2] =
        std::array::from_fn(|_| vec![[[0.; P]; BACKENDS.len()]; rounds]);
    for round in 0..=rounds {
        for order in 0..BACKENDS.len() {
            let index = (order + round) % BACKENDS.len();
            let backend = BACKENDS[index];
            let path = dir
                .join("logs")
                .join(round.to_string())
                .join(backend.name());
            let mut first: Option<(Meter, Vec<Vec<u8>>)> = None;
            for pos in 0..2 {
                let variant = (pos + round + index) % 2;
                let name = names[variant];
                let logs = path.join(name);
                let label = format!("round {round} {} {name}", backend.name());
                println!("ARM Linux {label}");
                let result = trial(
                    backend,
                    kernel,
                    dtb,
                    Mode::Bench,
                    &logs,
                    seed,
                    modes[variant].into(),
                )
                .map_err(|e| format!("{label}: {e}"))?;
                if !result.samples.iter().map(|s| s.phase).eq(phases) {
                    return Err(format!("{label}: incomplete ARM measurements"));
                }
                let mut serial =
                    vec![fs::read(logs.join("serial.log")).map_err(|e| e.to_string())?];
                if disk {
                    serial
                        .push(fs::read(logs.join("boot-2/serial.log")).map_err(|e| e.to_string())?);
                }
                if let Some((previous, transcript)) = &first {
                    previous
                        .compare(&result)
                        .map_err(|e| format!("{label}: {e}"))?;
                    if *transcript != serial {
                        return Err(format!("{label}: ARM serial transcripts differ"));
                    }
                }
                if round != 0 {
                    let sequence = order * 2 + pos;
                    for (i, s) in result.samples.iter().enumerate() {
                        times[variant][round - 1][index][i] = s.ns as f64;
                        let mut row = format!(
                            "{round},{sequence},{},{name},{},{}",
                            backend.name(),
                            s.phase,
                            s.ns
                        );
                        for value in &s.delta[..columns] {
                            use std::fmt::Write;
                            write!(row, ",{value}").unwrap();
                        }
                        writeln!(csv, "{row}").map_err(|e| e.to_string())?;
                    }
                }
                first = Some((result, serial));
            }
        }
    }
    let summary = cache_summary(&phases, &BACKENDS, names, &times[0], &times[1]);
    fs::write(dir.join("summary.csv"), summary).map_err(|e| e.to_string())?;
    println!("ARM Linux measurements in {}", dir.display());
    if disk && !quick {
        check_target(&times, phases.iter().position(|&p| p == "session").unwrap())?;
    }
    Ok(())
}

fn check_target<const P: usize>(times: &[Vec<Round<P>>; 2], session: usize) -> Result<(), String> {
    for (i, backend) in BACKENDS.iter().enumerate() {
        let [baseline, optimized] = times
            .each_ref()
            .map(|trials| quartiles(trials.iter().map(|t| t[i][session])).median);
        if optimized > baseline * 0.8 {
            return Err(format!(
                "{} missed the 20% ARM disk session target",
                backend.name()
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_target_uses_whole_session_medians_on_both_backends() {
        let mut times = [
            vec![[[10., 100.], [10., 200.]]; 3],
            vec![[[15., 80.], [15., 160.]]; 3],
        ];
        times[1][0][1][1] = 500.;
        check_target(&times, 1).unwrap();
        times[1][1][1][1] = 161.;
        assert!(check_target(&times, 1).unwrap_err().contains("tlb256"));
        times[1][1][1][1] = 150.;
        times[1][0][0][1] = 81.;
        times[1][1][0][1] = 81.;
        assert!(check_target(&times, 1).unwrap_err().contains("shadow"));
    }

    #[test]
    fn file_transfer_needs_new_bytes_and_a_write_flush() {
        let before = Counts {
            read_bytes: FILE_BYTES,
            written_bytes: FILE_BYTES,
            flushes: 1,
            ..Counts::default()
        };
        let mut after = before;
        after.written_bytes += FILE_BYTES;
        assert!(
            check_io("write", before, after)
                .unwrap_err()
                .contains("flush")
        );
        after.flushes += 1;
        check_io("write", before, after).unwrap();
        after.written_bytes -= 1;
        assert!(check_io("write", before, after).is_err());
        assert!(check_io("read", before, after).is_err());
        after.read_bytes += FILE_BYTES;
        check_io("read", before, after).unwrap();
    }

    #[test]
    fn compare_checks_banked_state_pending_devices_and_shutdown() {
        let trial = || Meter {
            states: ["boot", "shell", "shutdown"]
                .into_iter()
                .map(|phase| {
                    (
                        phase,
                        Snapshot {
                            key: ENTRY.into(),
                            left: 1,
                            cpu: State::default(),
                            sys: System::initial(),
                            board: super::super::tests::board(),
                            refills: 0,
                            faults: 0,
                            io: Counts::default(),
                            block: Block::default(),
                        },
                    )
                })
                .collect(),
            ..Meter::default()
        };
        let a = trial();
        let mut b = trial();
        a.compare(&b).unwrap();
        b.states[0].1.sys.saved[3] = 0x10;
        assert!(a.compare(&b).unwrap_err().contains("boot"));
        b = trial();
        b.states[1].1.board.deadline = 123;
        assert!(a.compare(&b).unwrap_err().contains("shell"));
        b = trial();
        b.states[2].1.board.poweroff = 1;
        assert!(a.compare(&b).unwrap_err().contains("shutdown"));
        b = trial();
        b.states[0].1.io.writes = 1;
        assert!(a.compare(&b).unwrap_err().contains("disk equal=false"));
    }
}
