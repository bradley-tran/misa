//! Same-cache pairs. Both trials perform identical state and disk checks.
//! Only the sampled member reads WHP counters at stopped-VP boundaries.
use crate::{
    abi::{Backend, CacheMode},
    bench::{host_info, stats::quartiles},
    whp::{
        Vm,
        counters::{self, Counters, NAMES},
    },
};
use std::{
    fmt::Write,
    fs,
    io::{Read, Seek},
    path::Path,
    time::Instant,
};

#[derive(Clone, Copy)]
pub struct Trial {
    pub cache: CacheMode,
    // None preserves ordinary benchmark and interactive behavior.
    pub sampling: Option<bool>,
}

impl From<CacheMode> for Trial {
    fn from(cache: CacheMode) -> Self {
        Self {
            cache,
            sampling: None,
        }
    }
}

struct Phase {
    name: &'static str,
    elapsed: u64,
    inclusive: u64,
    query_ns: u64,
    guest: Vec<u64>,
    vp: Option<Counters>,
}

#[derive(Default)]
pub struct Profile {
    pub sampling: Option<bool>,
    outer: Option<Instant>,
    before: Option<(Counters, u64)>,
    boot: Option<Counters>,
    total: Option<Counters>,
    query_ns: u64,
    phases: Vec<Phase>,
    disk: Vec<u8>,
}

fn elapsed(start: Instant) -> u64 {
    start.elapsed().as_nanos() as u64
}

impl Profile {
    pub fn start(&mut self, vm: &Vm, disk_boot: bool) -> Instant {
        self.outer = self.sampling.map(|_| Instant::now());
        if self.sampling == Some(true) {
            let start = Instant::now();
            let before = Counters::read(vm);
            let ns = elapsed(start);
            self.query_ns += ns;
            if disk_boot {
                self.boot = Some(before.clone());
            }
            self.before = Some((before, ns));
        }
        Instant::now()
    }

    pub fn stop(&mut self, vm: &Vm, name: &'static str, ns: u64, guest: &[u64]) {
        let Some(outer) = self.outer.take() else {
            return;
        };
        let (vp, inclusive, query_ns) = if let Some((before, first)) = self.before.take() {
            let start = Instant::now();
            let after = Counters::read(vm);
            let last = elapsed(start);
            let inclusive = elapsed(outer);
            self.query_ns += last;
            (Some(after.since(&before)), inclusive, first + last)
        } else {
            (None, elapsed(outer), 0)
        };
        self.phases.push(Phase {
            name,
            elapsed: ns,
            inclusive,
            query_ns,
            guest: guest.to_vec(),
            vp,
        });
    }

    // The ARM disk session also includes guest work between timed phases.
    // Subtract before dropping each partition, even on a cold reboot.
    pub fn finish_boot(&mut self, vm: &Vm) {
        if let Some(before) = self.boot.take() {
            let start = Instant::now();
            let after = Counters::read(vm);
            self.query_ns += elapsed(start);
            let delta = after.since(&before);
            if let Some(total) = &mut self.total {
                total.add_boot(delta);
            } else {
                self.total = Some(delta);
            }
        }
    }

    pub fn session(&mut self, ns: u64, guest: &[u64]) {
        if self.sampling.is_some() {
            self.phases.push(Phase {
                name: "session",
                elapsed: ns,
                inclusive: ns,
                query_ns: self.query_ns,
                guest: guest.to_vec(),
                vp: self.total.take(),
            });
        }
    }

    // The exclusive temporary handle is deleted on close. Read its final
    // contents only after the last sync, ext2 validation and session timer.
    pub fn capture_disk(&mut self, file: &mut fs::File) -> Result<(), String> {
        if self.sampling.is_some() {
            file.rewind()
                .and_then(|()| file.read_to_end(&mut self.disk))
                .map_err(|e| format!("reading private disk: {e}"))?;
        }
        Ok(())
    }
}

fn order(round: usize, backend: usize) -> [bool; 2] {
    let first = !(round + backend).is_multiple_of(2);
    [first, !first]
}

impl Phase {
    fn write(&self, csv: &mut String) {
        let status = match &self.vp {
            None => "off",
            Some(v) if v.issues.is_empty() => "ok",
            Some(v) => &v.issues,
        };
        write!(
            csv,
            ",{},{},{},{},{}",
            self.name, self.elapsed, self.inclusive, self.query_ns, status
        )
        .unwrap();
        for n in &self.guest {
            write!(csv, ",{n}").unwrap();
        }
        for i in 0..NAMES.len() {
            match self.vp.as_ref().and_then(|v| v.values[i]) {
                Some(n) => write!(csv, ",{n}").unwrap(),
                None => csv.push_str(",NA"),
            }
        }
        csv.push('\n');
    }
}

struct Pair {
    off: Vec<Phase>,
    on: Vec<Phase>,
}

fn summary(backends: &[Backend], phases: &[&str], pairs: &[Vec<Pair>]) -> String {
    let mut csv = String::from(
        "phase,backend,off_q1_ns,off_median_ns,off_q3_ns,on_q1_ns,on_median_ns,on_q3_ns,paired_q1_ns,paired_median_ns,paired_q3_ns,paired_median_pct,query_median_ns",
    );
    for name in NAMES {
        write!(csv, ",median_{name}").unwrap();
    }
    csv.push('\n');
    for (p, phase) in phases.iter().enumerate() {
        for (backend, trials) in backends.iter().zip(pairs) {
            let times = trials
                .iter()
                .map(|t| (t.off[p].inclusive as f64, t.on[p].inclusive as f64));
            let a = quartiles(times.clone().map(|(a, _)| a));
            let b = quartiles(times.clone().map(|(_, b)| b));
            let d = quartiles(times.clone().map(|(a, b)| b - a));
            let pct = quartiles(times.map(|(a, b)| 100. * (b - a) / a)).median;
            let query = quartiles(trials.iter().map(|t| t.on[p].query_ns as f64)).median;
            write!(
                csv,
                "{phase},{},{},{},{},{},{},{},{},{},{},{pct:.6},{query}",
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
            for i in 0..NAMES.len() {
                let values = trials
                    .iter()
                    .map(|t| t.on[p].vp.as_ref().unwrap().values[i])
                    .collect::<Option<Vec<_>>>();
                if let Some(values) = values {
                    let median = quartiles(values.into_iter().map(|x| x as f64)).median;
                    write!(csv, ",{median}").unwrap();
                } else {
                    csv.push_str(",NA");
                }
            }
            csv.push('\n');
            println!(
                "{phase:7} {:7} paired change {pct:+.3}%  queries {query} ns",
                backend.name()
            );
        }
    }
    csv
}

pub enum Workload {
    Rv32Disk,
    ArmRam,
    ArmDisk,
}

struct Completed<T> {
    profile: Profile,
    state: T,
    serial: Vec<Vec<u8>>,
}

impl<T: PartialEq> Completed<T> {
    fn compare(&self, other: &Self, columns: &str) -> Result<(), String> {
        if self.state != other.state {
            return Err("guest checkpoints differ".into());
        }
        if self.serial != other.serial {
            return Err("serial logs differ".into());
        }
        if self.profile.disk != other.profile.disk {
            return Err("private disks differ".into());
        }
        for (a, b) in self.profile.phases.iter().zip(&other.profile.phases) {
            for ((x, y), key) in a.guest.iter().zip(&b.guest).zip(columns.split(',')) {
                if x != y {
                    return Err(format!("{}: {key} differs ({x} vs {y})", a.name));
                }
            }
        }
        Ok(())
    }
}

pub fn run<T: PartialEq>(
    workload: Workload,
    quick: bool,
    backends: &[Backend],
    phases: &[&str],
    columns: &str,
    trial: impl Fn(Backend, &Path, Trial) -> Result<(Profile, T), String>,
) -> Result<(), String> {
    let rounds = if quick { 3 } else { 11 };
    let (workload, disk, cache) = match workload {
        Workload::Rv32Disk => ("rv32-disk", true, CacheMode::Reuse),
        Workload::ArmRam => ("arm-ram", false, CacheMode::Reuse),
        Workload::ArmDisk => ("arm-disk", true, CacheMode::ArmDisk),
    };
    let layout = cache.layout().unwrap();
    let disk_bytes = if disk {
        crate::devices::DISK_BYTES as usize
    } else {
        0
    };
    let mut dir = Path::new("target/misa-bench/whp").join(workload);
    if quick {
        dir.push("quick");
    }
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let details = format!(
        "workload = '{workload}'\nram_mib = 128\ndisk_mib = {}\ncache = '{cache:?}'\ncache_bytes = {}\ncache_ways = {}\n{}",
        disk_bytes >> 20,
        layout.size(),
        layout.ways,
        counters::capabilities()
    );
    let info = host_info(rounds, quick, &details)?;
    fs::write(dir.join("host.json"), info).map_err(|e| e.to_string())?;
    let columns = columns.replace(",faults,", ",local_x64_faults,");
    let width = columns.split(',').count();
    let mut csv = format!(
        "round,order,backend,sampling,phase,elapsed_ns,inclusive_ns,query_ns,counter_status,{columns},{}\n",
        NAMES.join(",")
    );
    let mut pairs: Vec<Vec<Pair>> = backends.iter().map(|_| Vec::new()).collect();
    for round in 0..=rounds {
        for slot in 0..backends.len() {
            let i = (slot + round) % backends.len();
            let backend = backends[i];
            let label = format!("{workload} round {round} {}", backend.name());
            let path = dir
                .join("logs")
                .join(round.to_string())
                .join(backend.name());
            let mut measure = |pos: usize, on: bool| -> Result<Completed<T>, String> {
                let name = if on { "on" } else { "off" };
                let logs = path.join(name);
                println!("{label} sampling {name}");
                let config = Trial {
                    cache,
                    sampling: Some(on),
                };
                let (profile, state) =
                    trial(backend, &logs, config).map_err(|e| format!("{label} {name}: {e}"))?;
                if !profile
                    .phases
                    .iter()
                    .map(|p| p.name)
                    .eq(phases.iter().copied())
                    || profile
                        .phases
                        .iter()
                        .any(|p| p.vp.is_some() != on || p.guest.len() != width)
                    || profile.disk.len() != disk_bytes
                {
                    return Err(format!("{label} {name}: incomplete measurements"));
                }
                let mut serial =
                    vec![fs::read(logs.join("serial.log")).map_err(|e| e.to_string())?];
                if disk {
                    serial
                        .push(fs::read(logs.join("boot-2/serial.log")).map_err(|e| e.to_string())?);
                }
                if round != 0 {
                    for p in &profile.phases {
                        write!(csv, "{round},{},{},{name}", slot * 2 + pos, backend.name())
                            .unwrap();
                        p.write(&mut csv);
                    }
                }
                Ok(Completed {
                    profile,
                    state,
                    serial,
                })
            };
            let [a, b] = order(round, i);
            let first = measure(0, a)?;
            let second = measure(1, b)?;
            first
                .compare(&second, &columns)
                .map_err(|e| format!("{label}: {e}"))?;
            if round != 0 {
                let (on, off) = if a { (first, second) } else { (second, first) };
                pairs[i].push(Pair {
                    off: off.profile.phases,
                    on: on.profile.phases,
                });
            }
        }
    }
    fs::write(dir.join("samples.csv"), csv).map_err(|e| e.to_string())?;
    fs::write(dir.join("summary.csv"), summary(backends, phases, &pairs))
        .map_err(|e| e.to_string())?;
    println!("WHP measurements in {}", dir.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairs_check_observable_state_and_all_deterministic_counters() {
        let result = || Completed {
            state: 42,
            serial: vec![b"console".to_vec()],
            profile: Profile {
                disk: vec![1, 2],
                phases: vec![Phase {
                    name: "read",
                    elapsed: 1,
                    inclusive: 2,
                    query_ns: 0,
                    guest: vec![10, 20],
                    vp: None,
                }],
                ..Profile::default()
            },
        };
        let first = result();
        let mut second = result();
        let compare = |other: &Completed<i32>| first.compare(other, "translations,whp_returns");
        second.profile.phases[0].inclusive += 10;
        compare(&second).unwrap();
        second.profile.phases[0].guest[1] += 1;
        assert!(compare(&second).unwrap_err().contains("whp_returns"));
        second.profile.disk[1] = 0;
        assert!(compare(&second).unwrap_err().contains("disks"));
        second.serial[0].push(0);
        assert!(compare(&second).unwrap_err().contains("serial"));
        second.state += 1;
        assert!(compare(&second).unwrap_err().contains("checkpoints"));
    }

    #[test]
    fn alternate_first_member_for_each_backend() {
        for b in 0..4 {
            for r in 0..11 {
                let [a, b2] = order(r, b);
                assert_ne!(a, b2);
                assert_eq!(order(r + 1, b), [b2, a]);
            }
        }
    }

    #[test]
    fn overhead_uses_inclusive_same_round_differences() {
        let phase = |n, on: bool| {
            vec![Phase {
                name: "boot",
                elapsed: 1,
                inclusive: n,
                query_ns: 3,
                guest: vec![],
                vp: on.then_some(Counters {
                    values: [None; NAMES.len()],
                    issues: "missing".into(),
                }),
            }]
        };
        let pairs = [(100, 99), (200, 240), (90, 100)].map(|(a, b)| Pair {
            off: phase(a, false),
            on: phase(b, true),
        });
        let csv = summary(&[Backend::Shadow], &["boot"], &[pairs.into()]);
        assert!(csv.contains("boot,shadow,95,100,150,99.5,100,170,4.5,10,25,11.111111,3,NA"));
    }
}
