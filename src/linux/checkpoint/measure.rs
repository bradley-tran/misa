//! Paired, stopped-VP captures. Every replay checks its entire suffix against
//! an uninterrupted guest, including the RAM that reboot is about to destroy.
use super::*;
use crate::{
    bench::{host_info, stats::quartiles},
    whp::{counters, dirty::Bitmap},
};
use std::{
    io::{Read, Seek, SeekFrom},
    ops::Range,
    time::Instant,
};

const POINTS: [&str; 4] = ["prompt", "written", "reboot", "poweroff"];

fn ns(start: Instant) -> u64 {
    start.elapsed().as_nanos() as u64
}

#[derive(Default)]
struct Sample {
    setup: u64,
    guest: u64,
    capture: u64,
    restore: u64,
    query: u64,
    save: u64,
    load: u64,
    vp: usize,
    host: usize,
    overlap: usize,
    ram: usize,
    disk: usize,
    restore_ram: usize,
    restore_disk: usize,
    retained: usize,
}

struct Pages {
    runs: Vec<Range<usize>>,
    bytes: Vec<u8>,
}

impl Pages {
    fn capture(
        bitmap: &Bitmap,
        mut read: impl FnMut(Range<usize>, &mut [u8]) -> io::Result<()>,
    ) -> Result<Self, String> {
        let mut runs: Vec<Range<usize>> = Vec::new();
        for (i, &word) in bitmap.0.iter().enumerate() {
            let mut bits = word;
            while bits != 0 {
                let at = (i * 64 + bits.trailing_zeros() as usize) * PAGE;
                if let Some(last) = runs.last_mut()
                    && last.end == at
                {
                    last.end += PAGE;
                } else {
                    runs.push(at..at + PAGE);
                }
                bits &= bits - 1;
            }
        }
        let mut bytes = vec![0; bitmap.count() * PAGE];
        let mut rest = bytes.as_mut_slice();
        for r in &runs {
            let (dst, next) = rest.split_at_mut(r.len());
            read(r.clone(), dst).map_err(err)?;
            rest = next;
        }
        Ok(Self { runs, bytes })
    }
    fn apply(
        &self,
        mut write: impl FnMut(Range<usize>, &[u8]) -> io::Result<()>,
    ) -> Result<(), String> {
        let mut rest = self.bytes.as_slice();
        for r in &self.runs {
            let (data, next) = rest.split_at(r.len());
            write(r.clone(), data).map_err(err)?;
            rest = next;
        }
        Ok(())
    }
}

struct Delta {
    state: State,
    ram: Pages,
    disk: Pages,
}

impl Delta {
    fn capture(g: &mut dyn Guest, sample: &mut Sample) -> Result<Self, String> {
        let state = g.state();
        let (vm, disk) = g.parts();
        let start = Instant::now();
        let epoch = vm.take_dirty()?;
        sample.query = ns(start);
        let mut union = epoch.vp;
        sample.vp = union.count();
        sample.host = epoch.host.ram.count();
        for (v, h) in union.0.iter_mut().zip(epoch.host.ram.0) {
            *v |= h;
        }
        sample.overlap = sample.vp + sample.host - union.count();
        let memory = &vm.memory()[RAM..];
        let ram = Pages::capture(&union, |r, dst| {
            dst.copy_from_slice(&memory[r]);
            Ok(())
        })?;
        let disk = Pages::capture(&epoch.host.disk, |r, dst| {
            disk.seek(SeekFrom::Start(r.start as u64))?;
            disk.read_exact(dst)
        })?;
        sample.ram = ram.bytes.len();
        sample.disk = disk.bytes.len();
        Ok(Self { state, ram, disk })
    }

    fn apply(&self, guest: &mut dyn Guest) -> Result<(), String> {
        let (vm, disk) = guest.parts();
        let memory = &mut vm.memory()[RAM..];
        self.ram.apply(|r, src| {
            memory[r].copy_from_slice(src);
            Ok(())
        })?;
        self.disk.apply(|r, src| {
            disk.seek(SeekFrom::Start(r.start as u64))?;
            disk.write_all(src)
        })?;
        guest.restore(&self.state);
        Ok(())
    }
}

fn compare(name: &str, a: &[u8], b: &[u8]) -> Result<(), String> {
    if a != b {
        let at = a
            .iter()
            .zip(b)
            .position(|(x, y)| x != y)
            .unwrap_or(a.len().min(b.len()));
        return Err(format!(
            "{name} differs at {at:#x} ({:?} vs {:?})",
            a.get(at),
            b.get(at)
        ));
    }
    Ok(())
}

impl Full {
    fn verify(&self, g: &mut dyn Guest) -> Result<(), String> {
        let state = g.state();
        if self.state != state {
            compare(
                "machine state",
                &serde_json::to_vec(&self.state).unwrap(),
                &serde_json::to_vec(&state).unwrap(),
            )?;
            return Err("internal machine state mismatch".into());
        }
        let (vm, file) = g.parts();
        compare("RAM", &self.ram, &vm.memory()[RAM..])?;
        compare("disk", &self.disk, &disk::snapshot(file)?)
    }
}

#[derive(Default)]
struct Reference(Vec<(Full, Vec<u8>)>);

impl Reference {
    fn check(&mut self, i: usize, g: &mut dyn Guest, path: &Path) -> Result<(), String> {
        let log = fs::read(path).map_err(err)?;
        if let Some((expected, serial)) = self.0.get(i) {
            expected.verify(g)?;
            compare("serial", serial, &log)
        } else {
            let full = Full::capture(g)?;
            let s = &full.state.session;
            let ok = match i {
                0 => Target::Prompt.stop(s),
                1 => Target::Written.stop(s) && !s.clean,
                2 => s.stage == Stage::Reboot && s.clean,
                _ => s.stage == Stage::Shutdown && s.clean,
            };
            if !ok {
                return Err(format!("unexpected session at {}", POINTS[i]));
            }
            let counts = match &full.state.machine {
                MachineState::Rv32 { devices, .. } => devices.counts,
                MachineState::Arm { counts, .. } => *counts,
            };
            if counts.errors != 0
                || (i == 1 && (counts.written_bytes < 1 << 20 || counts.flushes == 0))
                || (i == 3 && counts.read_bytes < 1 << 20)
            {
                return Err(format!("unexpected I/O at {}: {counts:?}", POINTS[i]));
            }
            self.0.push((full, log));
            Ok(())
        }
    }
}

struct Trial<'a> {
    cfg: Config,
    kernel: &'a [u8],
    seed: &'a [u8],
    dir: &'a Path,
    installed: usize,
}

impl Trial<'_> {
    fn drive(
        &self,
        g: &mut dyn Guest,
        branch: &str,
        i: usize,
    ) -> Result<(std::path::PathBuf, u64), String> {
        let path = self.dir.join(format!("{branch}-{}.log", POINTS[i]));
        let mut log = File::create(&path).map_err(err)?;
        let target = match i {
            0 => Target::Prompt,
            1 => Target::Written,
            _ => Target::End,
        };
        let start = Instant::now();
        let stop = g.drive(target, &mut log)?;
        if !matches!(
            (i, stop),
            (0 | 1, Stop::Paused) | (2, Stop::Reboot) | (3, Stop::Shutdown)
        ) {
            return Err(format!("unexpected guest exit at {}", POINTS[i]));
        }
        Ok((path, ns(start)))
    }

    fn second(
        &self,
        disk: &mut File,
        branch: &str,
        reference: &mut Reference,
    ) -> Result<(), String> {
        let mut g = create(self.cfg, self.kernel, disk, true)?;
        let (path, _) = self.drive(&mut *g, branch, 3)?;
        reference.check(3, &mut *g, &path)
    }

    fn files(&self, full: &Full, s: &mut Sample) -> Result<(), String> {
        let path = self
            .dir
            .join(format!("capture-{}.misa", std::process::id()));
        let start = Instant::now();
        file::write(&path, self.cfg, self.kernel, full)?;
        s.save = ns(start);
        let start = Instant::now();
        let result = file::read(&path);
        s.load = ns(start);
        fs::remove_file(&path).map_err(err)?;
        let (cfg, kernel, loaded) = result?;
        if cfg != self.cfg
            || kernel != self.kernel
            || full.state != loaded.state
            || full.ram != loaded.ram
            || full.disk != loaded.disk
        {
            return Err("full file round trip changed checkpoint".into());
        }
        Ok(())
    }

    fn run(&self, dirty: bool, reference: &mut Reference) -> Result<[Sample; 2], String> {
        fs::create_dir_all(self.dir).map_err(err)?;
        let mut disk = disk::private().map_err(err)?;
        disk.write_all(self.seed).map_err(err)?;
        disk.sync_all().map_err(err)?;
        let mut guest = create(self.cfg, self.kernel, &mut disk, false)?;
        let mut samples = [Sample::default(), Sample::default()];
        if dirty {
            let start = Instant::now();
            guest.parts().0.track()?;
            samples[0].setup = ns(start);
        }
        let mut deltas = Vec::new();
        let mut full = Vec::new();
        for (i, s) in samples.iter_mut().enumerate() {
            let (path, elapsed) = self.drive(&mut *guest, "source", i)?;
            s.guest = elapsed;
            let start = Instant::now();
            if dirty {
                deltas.push(Delta::capture(&mut *guest, s)?);
            } else {
                let cp = Full::capture(&mut *guest)?;
                s.ram = cp.ram.len();
                s.disk = cp.disk.len();
                full.push(cp);
            }
            s.capture = ns(start);
            reference.check(i, &mut *guest, &path)?;
        }
        let (path, _) = self.drive(&mut *guest, "source", 2)?;
        reference.check(2, &mut *guest, &path)?;
        drop(guest);
        self.second(&mut disk, "source", reference)?;
        for (i, s) in samples.iter_mut().enumerate() {
            let start = Instant::now();
            let mut copy = disk::private().map_err(err)?;
            let mut replay = if dirty {
                copy.write_all(self.seed).map_err(err)?;
                let mut g = create(self.cfg, self.kernel, &mut copy, false)?;
                for delta in &deltas[..=i] {
                    delta.apply(&mut *g)?;
                }
                disk::validate_disk(g.parts().1, false).map_err(err)?;
                g
            } else {
                full[i].restore(self.cfg, self.kernel, &mut copy)?
            };
            s.restore = ns(start);
            // Installed kernel and DTB are copied by both fresh constructors.
            s.restore_ram = self.installed
                + if dirty {
                    deltas[..=i].iter().map(|d| d.ram.bytes.len()).sum()
                } else {
                    s.ram
                };
            s.restore_disk = self.seed.len()
                + if dirty {
                    deltas[..=i].iter().map(|d| d.disk.bytes.len()).sum()
                } else {
                    0
                };
            s.retained = if dirty {
                s.restore_ram + s.restore_disk - (self.installed - self.kernel.len())
            } else {
                self.kernel.len() + s.ram + s.disk
            };
            reference.0[i]
                .0
                .verify(&mut *replay)
                .map_err(|e| format!("immediate {} restore: {e}", POINTS[i]))?;
            let branch = POINTS[i];
            for (j, point) in POINTS.iter().enumerate().take(3).skip(i + 1) {
                let (path, _) = self.drive(&mut *replay, branch, j)?;
                reference
                    .check(j, &mut *replay, &path)
                    .map_err(|e| format!("{branch} replay {point}: {e}"))?;
            }
            drop(replay);
            self.second(&mut copy, branch, reference)?;
        }
        // Keep serialization and disk flushes out of all capture/restore intervals.
        for (cp, s) in full.iter().zip(&mut samples) {
            self.files(cp, s)?;
        }
        Ok(samples)
    }
}

const METRICS: [&str; 13] = [
    "setup_ns",
    "guest_ns",
    "capture_ns",
    "restore_ns",
    "query_ns",
    "save_ns",
    "load_ns",
    "ram_bytes",
    "disk_bytes",
    "restore_ram_bytes",
    "restore_disk_bytes",
    "retained_bytes",
    "host_only_pages",
];
impl Sample {
    fn values(&self) -> [u64; 13] {
        [
            self.setup,
            self.guest,
            self.capture,
            self.restore,
            self.query,
            self.save,
            self.load,
            self.ram as u64,
            self.disk as u64,
            self.restore_ram as u64,
            self.restore_disk as u64,
            self.retained as u64,
            (self.host - self.overlap) as u64,
        ]
    }
}

pub(super) fn run(arm: bool, kernel: &[u8], seed: &Path, quick: bool) -> Result<(), String> {
    if !quick && env!("MISA_PROFILE") != "release" {
        return Err("use --release for checkpoint measurements".into());
    }
    crate::whp::dirty::require_tracking()?;
    let mut source = File::open(seed).map_err(|e| format!("{}: {e}", seed.display()))?;
    disk::validate_disk(&mut source, true).map_err(err)?;
    let seed = disk::snapshot(&mut source)?;
    let installed = kernel.len()
        + if arm {
            linux_guest::device_tree(true)
                .map_err(|e| e.to_string())?
                .len()
        } else {
            super::super::load(kernel, 128, true)?.dtb.len()
        };
    let rounds = if quick { 3 } else { 11 };
    let backends = if arm {
        &[Backend::Shadow, Backend::Tlb256][..]
    } else {
        &Backend::ALL
    };
    let name = if arm { "arm" } else { "rv32" };
    let mut dir = Path::new("target/misa-bench/checkpoint").join(name);
    if quick {
        dir.push("quick");
    }
    fs::create_dir_all(&dir).map_err(err)?;
    let details = format!(
        "arch = '{name}'\nram_mib = 128\ndisk_mib = 32\npage_bytes = {PAGE}\nkernel_bytes = {}\ninstalled_bytes = {installed}\n{}",
        kernel.len(),
        counters::capabilities()
    );
    fs::write(dir.join("host.json"), host_info(rounds, quick, &details)?).map_err(err)?;
    let mut csv = File::create(dir.join("samples.csv")).map_err(err)?;
    writeln!(
        csv,
        "round,order,backend,method,point,vp_pages,host_pages,overlap_pages,{}",
        METRICS.join(",")
    )
    .map_err(err)?;
    let mut pairs: Vec<Vec<[[Sample; 2]; 2]>> = backends.iter().map(|_| Vec::new()).collect();
    for round in 0..=rounds {
        for slot in 0..backends.len() {
            let idx = (round + slot) % backends.len();
            let backend = backends[idx];
            let cfg = Config {
                arm,
                backend,
                mib: 128,
            };
            let mut reference = Reference::default();
            let mut pair: [[Sample; 2]; 2] = Default::default();
            for pos in 0..2 {
                let dirty = !(round + idx + pos).is_multiple_of(2);
                let method = if dirty { "dirty" } else { "full" };
                let label = format!("{name} round {round} {} {method}", backend.name());
                println!("{label}");
                let logs = dir
                    .join("logs")
                    .join(round.to_string())
                    .join(backend.name())
                    .join(method);
                let trial = Trial {
                    cfg,
                    kernel,
                    seed: &seed,
                    dir: &logs,
                    installed,
                };
                let samples = trial
                    .run(dirty, &mut reference)
                    .map_err(|e| format!("{label}: {e}"))?;
                if round != 0 {
                    for (s, point) in samples.iter().zip(POINTS) {
                        write!(
                            csv,
                            "{round},{},{},{method},{point},{},{},{}",
                            slot * 2 + pos,
                            backend.name(),
                            s.vp,
                            s.host,
                            s.overlap
                        )
                        .map_err(err)?;
                        for (n, metric) in s.values().into_iter().zip(METRICS) {
                            if dirty && matches!(metric, "save_ns" | "load_ns") {
                                write!(csv, ",NA").map_err(err)?;
                            } else {
                                write!(csv, ",{n}").map_err(err)?;
                            }
                        }
                        writeln!(csv).map_err(err)?;
                    }
                }
                pair[usize::from(dirty)] = samples;
            }
            if round != 0 {
                pairs[idx].push(pair);
            }
        }
    }
    let mut out = File::create(dir.join("summary.csv")).map_err(err)?;
    writeln!(out,"backend,point,metric,full_q1,full_median,full_q3,dirty_q1,dirty_median,dirty_q3,paired_q1,paired_median,paired_q3").map_err(err)?;
    for (backend, trials) in backends.iter().zip(pairs) {
        for (i, point) in POINTS[..2].iter().enumerate() {
            for (j, metric) in METRICS.iter().enumerate() {
                let data = trials
                    .iter()
                    .map(|p| (p[0][i].values()[j] as f64, p[1][i].values()[j] as f64));
                let a = quartiles(data.clone().map(|(a, _)| a));
                let b = quartiles(data.clone().map(|(_, b)| b));
                let diff = quartiles(data.map(|(a, b)| b - a));
                write!(out, "{},{point},{metric}", backend.name()).map_err(err)?;
                write!(out, ",{},{},{}", a.low, a.median, a.high).map_err(err)?;
                if matches!(*metric, "save_ns" | "load_ns") {
                    write!(out, ",NA,NA,NA,NA,NA,NA").map_err(err)?;
                } else {
                    for q in [b, diff] {
                        write!(out, ",{},{},{}", q.low, q.median, q.high).map_err(err)?;
                    }
                }
                writeln!(out).map_err(err)?;
            }
        }
    }
    println!("Verified checkpoint replays in {}", dir.display());
    Ok(())
}
