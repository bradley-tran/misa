//! One offline profile, frozen before either evaluation suite starts.
use super::*;
use crate::elf::ArmImage;
use program::{Machine, Stop};
use std::cmp::Reverse;

#[cfg(test)]
mod tests;

const TRAIN: &[u8] = include_bytes!("../../../tests/fixtures/arm-reg-train.elf");
const ELFS: [(&str, &[u8], u32); 2] = [
    (
        "arm-reg-filter",
        include_bytes!("../../../tests/fixtures/arm-reg-filter.elf"),
        0x0008_656e,
    ),
    (
        "arm-reg-stride",
        include_bytes!("../../../tests/fixtures/arm-reg-stride.elf"),
        0xf0d0_b260,
    ),
];
const ELF_ITERS: u32 = 32768;

fn rank(e: &Expected) -> [usize; 15] {
    let mut order = std::array::from_fn(|i| i);
    order.sort_unstable_by_key(|&i| (Reverse(e.reads[i] + e.writes[i]), i));
    order
}

fn train() -> Result<([usize; 15], String), String> {
    let e = reference::run_image(&ArmImage::load(TRAIN)?)?;
    if e.cpu.r[0] != 0x9f6b_09f0 {
        return Err(format!("unexpected training result {:#010x}", e.cpu.r[0]));
    }
    let ranking = rank(&e);
    let mut csv = String::from("rank,register,reads,writes,total\n");
    for (i, &r) in ranking.iter().enumerate() {
        let (reads, writes) = (e.reads[r], e.writes[r]);
        writeln!(csv, "{},r{r},{reads},{writes},{}", i + 1, reads + writes).unwrap();
    }
    Ok((ranking, csv))
}

fn guided(ranking: &[usize; 15]) -> [Variant<'_>; 3] {
    [("guided4", 4), ("guided6", 6), ("guided8", 8)].map(|(name, count)| Variant {
        name,
        legacy: false,
        pinned: &ranking[..count],
    })
}

fn elf_trial(
    image: &ArmImage,
    expected: &Expected,
    variant: Variant,
    backend: Backend,
    refills: [u32; 2],
) -> Result<Trial, String> {
    let plan = variant.plan();
    let volatile = plan.volatile_count();
    let mut m = Machine::new(image, backend, plan)?;
    let input = *state(&mut m.vm);
    let mut ns = [0; 2];
    let mut translations = [0; 2];
    let mut returns = [0; 2];
    for phase in 0..2 {
        if phase == 1 {
            *state(&mut m.vm) = input;
            m.vm.ram().copy_from_slice(&image.ram);
        }
        m.vm.prepare(image.entry.into(), expected.blocks)?;
        let before = (m.translations, m.returns);
        let start = Instant::now();
        let stop = m.execute(BLOCK_WORDS)?;
        ns[phase] = start.elapsed().as_nanos() as u64;
        translations[phase] = m.translations - before.0;
        returns[phase] = m.returns - before.1;
        if stop != Stop::Result(expected.cpu.r[0]) {
            return Err(format!(
                "phase {phase}: {stop} at {:#x}",
                m.vm.context().key
            ));
        }
        verify_phase(&mut m.vm, expected, RESULT, backend, refills[phase])?;
        if returns[phase] != translations[phase] + 1 || (phase == 1 && translations[1] != 0) {
            return Err(format!(
                "unexpected translations {translations:?}, WHP returns {returns:?}"
            ));
        }
    }
    Ok(Trial {
        ns,
        bytes: m.vm.code_bytes,
        translation_ns: 0,
        spills: refills.map(|n| n as usize * volatile),
        pretranslated: 0,
        translations,
        returns,
    })
}

enum Input {
    Trace(Trace),
    Elf(Box<ArmImage>),
}

struct Workload {
    name: &'static str,
    input: Input,
    expected: Expected,
    iterations: u32,
}

impl Workload {
    fn trace(name: &'static str, n: u32) -> Self {
        let trace = traces::make(name, n);
        Self {
            name,
            expected: reference::run(&trace, BLOCK_WORDS),
            input: Input::Trace(trace),
            iterations: if name == "empty" { 1 } else { n },
        }
    }

    fn elf(name: &'static str, bytes: &[u8], result: u32) -> Result<Self, String> {
        let image = ArmImage::load(bytes)?;
        let expected = reference::run_image(&image)?;
        if expected.cpu.r[0] != result {
            return Err(format!(
                "{name}: unexpected result {:#010x}",
                expected.cpu.r[0]
            ));
        }
        Ok(Self {
            name,
            input: Input::Elf(Box::new(image)),
            expected,
            iterations: ELF_ITERS,
        })
    }
}

struct Report {
    samples: String,
    summary: String,
    trials: usize,
    qualifies: [bool; 3],
}

impl Report {
    fn new() -> Self {
        Self {
            samples: String::from(
                "workload,backend,variant,phase,round,order,iterations,instructions,blocks,pretranslated_blocks,translations,code_bytes,elapsed_ns,register_reads,register_writes,entry_loads,exit_stores,spills,reloads,refills,local_faults,whp_returns\n",
            ),
            summary: String::from(
                "workload,backend,variant,phase,code_bytes,register_reads,register_writes,spills,reloads,q1_ns,median_ns,q3_ns,paired_memory_q1_ns,paired_memory_median_ns,paired_memory_q3_ns,fixed_control,paired_fixed_q1_ns,paired_fixed_median_ns,paired_fixed_q3_ns\n",
            ),
            trials: 0,
            qualifies: [true; 3],
        }
    }

    fn measure(
        &mut self,
        w: Workload,
        variants: &[Variant; 3],
        rounds: usize,
        offset: usize,
    ) -> Result<(), String> {
        let elf = matches!(w.input, Input::Elf(_));
        // Legacy keys are only valid in the pretranslated flat trace VM.
        let controls = &VARIANTS[usize::from(elf)..];
        let plans = [controls, variants].concat();
        let e = &w.expected;
        let refills = BACKENDS.map(|b| e.refills(b));
        let mut samples = BACKENDS.map(|_| {
            (0..plans.len())
                .map(|_| Vec::with_capacity(rounds))
                .collect::<Vec<_>>()
        });
        let name = w.name;
        let iterations = w.iterations;
        for round in 0..=rounds {
            for b in 0..BACKENDS.len() {
                let bi = (b + round + offset) % BACKENDS.len();
                let backend = BACKENDS[bi];
                for order in 0..plans.len() {
                    let i = (order + round + offset + bi) % plans.len();
                    let v = plans[i];
                    let t = match &w.input {
                        Input::Trace(trace) => trial(trace, e, v, backend, refills[bi]),
                        Input::Elf(image) => elf_trial(image, e, v, backend, refills[bi]),
                    }
                    .map_err(|err| format!("{name} {backend:?} {} round {round}: {err}", v.name))?;
                    if round == 0 {
                        continue;
                    }
                    for (p, phase) in ["cold", "warm"].into_iter().enumerate() {
                        let refill = refills[bi][p];
                        let faults = if backend.is_shadow() { refill } else { 0 };
                        let sync = v.pinned.len() * t.returns[p];
                        let saves = t.spills[p];
                        writeln!(self.samples,
                            "{name},{},{},{phase},{round},{order},{iterations},{},{},{},{},{},{},{},{},{sync},{sync},{saves},{saves},{refill},{faults},{}",
                            backend.name(), v.name, e.instructions, e.blocks, t.pretranslated,
                            t.translations[p], t.bytes, t.ns[p], v.unpinned(&e.reads), v.unpinned(&e.writes), t.returns[p]
                        ).unwrap();
                    }
                    samples[bi][i].push(t);
                    self.trials += 1;
                }
            }
        }
        for (backend, samples) in BACKENDS.into_iter().zip(samples) {
            self.summarize(&w, backend, &plans, &samples);
        }
        Ok(())
    }

    fn summarize(
        &mut self,
        w: &Workload,
        backend: Backend,
        plans: &[Variant],
        samples: &[Vec<Trial>],
    ) {
        let memory = plans.iter().position(|v| v.name == "memory").unwrap();
        let controls = &plans[..plans.len() - self.qualifies.len()];
        let name = w.name;
        let e = &w.expected;
        let iterations = w.iterations;
        for (p, phase) in ["cold", "warm"].into_iter().enumerate() {
            let time = |t: &Trial| t.ns[p] as f64 / iterations as f64;
            let mut medians = Vec::new();
            for (i, (v, ts)) in plans.iter().zip(samples).enumerate() {
                let paired = |idx: usize| {
                    quartiles(ts.iter().zip(&samples[idx]).map(|(a, b)| time(a) - time(b)))
                };
                let q = quartiles(ts.iter().map(time));
                let m = paired(memory);
                let saves = ts[0].spills[p];
                write!(self.summary,
                        "{name},{},{},{phase},{},{},{},{saves},{saves},{:.5},{:.5},{:.5},{:.5},{:.5},{:.5},",
                        backend.name(), v.name, ts[0].bytes, v.unpinned(&e.reads), v.unpinned(&e.writes),
                        q.low, q.median, q.high, m.low, m.median, m.high
                    ).unwrap();
                if let Some(g) = i.checked_sub(controls.len()) {
                    let fixed = controls
                        .iter()
                        .position(|c| c.pinned.len() == v.pinned.len())
                        .unwrap();
                    let f = paired(fixed);
                    writeln!(
                        self.summary,
                        "{},{:.5},{:.5},{:.5}",
                        plans[fixed].name, f.low, f.median, f.high
                    )
                    .unwrap();
                    if matches!(w.input, Input::Elf(_)) && p == 1 {
                        self.qualifies[g] &= m.high < 0.0 && f.high < 0.0;
                    }
                } else {
                    self.summary.push_str(",,,\n");
                }
                medians.push(format!("{}={:.2}", v.name, q.median));
            }
            if p == 1 {
                println!(
                    "{name:14} {:7} warm ns/iteration  {}",
                    backend.name(),
                    medians.join("  ")
                );
            }
        }
    }
}

pub fn run_guided(quick: bool) -> Result<(), String> {
    if !quick && env!("MISA_PROFILE") != "release" {
        return Err(
            "use cargo run --release -- bench arm --profile-guided for reference measurements"
                .into(),
        );
    }
    let rounds = if quick { 3 } else { 11 };
    let n = if quick { 4096 } else { 65536 };
    let host = host_info(
        rounds,
        quick,
        &format!(
            "experiment = 'arm-profile-guided'\n            training = 'arm-reg-train'\n            trace_iterations = {n}\n            elf_iterations = {ELF_ITERS}"
        ),
    )?;
    let (ranking, training) = train()?;
    let variants = guided(&ranking);
    for v in variants {
        println!("{}: {:?}", v.name, v.pinned);
    }
    let mut report = Report::new();
    for (i, name) in traces::NAMES.into_iter().enumerate() {
        report.measure(Workload::trace(name, n), &variants, rounds, i)?;
    }
    for (i, (name, bytes, result)) in ELFS.into_iter().enumerate() {
        report.measure(
            Workload::elf(name, bytes, result)?,
            &variants,
            rounds,
            traces::NAMES.len() + i,
        )?;
    }
    let root = Path::new("target/misa-bench/arm/profile-guided");
    let dir = if quick {
        root.join("quick")
    } else {
        root.to_owned()
    };
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    for (file, data) in [
        ("host.json", host.as_slice()),
        ("training.csv", training.as_bytes()),
        ("samples.csv", report.samples.as_bytes()),
        ("summary.csv", report.summary.as_bytes()),
    ] {
        fs::write(dir.join(file), data).map_err(|e| e.to_string())?;
    }
    if !quick {
        let winners: Vec<_> = variants
            .iter()
            .zip(report.qualifies)
            .filter_map(|(v, ok)| ok.then_some(v.name))
            .collect();
        println!("Passed both warm ELF comparisons on both backends: {winners:?}");
    }
    println!(
        "Verified {} measured trials. Results in {}",
        report.trials,
        dir.display()
    );
    Ok(())
}
