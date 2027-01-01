//! Same-host comparison of the public RV64 backends and a private 2 MiB
//! shadow policy. Each variant starts in its own fresh WHP partition.
use super::*;
use program::Machine;
use std::time::Instant;
use sv39::{PagingStats, System};
use workload::{Case, Kind::*, Program, RESET, ROOT_A, ROOT_B};
mod report;
mod workload;

const WARM: usize = 65_536;
const SWITCHES: usize = 64;
const VARIANTS: usize = 5;

#[derive(Clone, Copy)]
struct Variant {
    backend: Backend,
    large: bool,
}

impl Variant {
    fn name(self) -> &'static str {
        if self.large {
            "shadow-2m"
        } else {
            self.backend.name()
        }
    }
}

const CONFIGS: [Variant; VARIANTS] = [
    Variant {
        backend: Backend::Shadow,
        large: false,
    },
    Variant {
        backend: Backend::Shadow,
        large: true,
    },
    Variant {
        backend: Backend::Tlb64,
        large: false,
    },
    Variant {
        backend: Backend::Tlb256,
        large: false,
    },
    Variant {
        backend: Backend::Tlb1024,
        large: false,
    },
];

#[derive(Debug, Default, PartialEq)]
struct Counters {
    refills: usize,
    faults: usize,
    paging: PagingStats,
    translations: usize,
}

#[derive(Debug)]
struct Sample {
    phase: &'static str,
    unit: &'static str,
    operations: usize,
    ns: u64,
    blocks: usize,
    counts: Counters,
    bytes: usize,
    setup_bytes: usize,
    returns: usize,
}

impl Sample {
    fn time(&self) -> f64 {
        self.ns as f64 / self.operations as f64
    }
}

#[derive(PartialEq)]
struct State {
    pc: u64,
    sys: System,
    x: [u64; 32],
    f: [u64; 32],
    fcsr: u32,
    reservation: u32,
    ram: Vec<u8>,
}

impl State {
    fn read(m: &mut Machine) -> Self {
        let c = m.ctx();
        Self {
            pc: c.exec.key,
            sys: c.sys,
            x: c.x,
            f: c.f,
            fcsr: c.fcsr,
            reservation: c.reservation,
            ram: m.vm.ram().to_vec(),
        }
    }
}

// Exact counter predictions for one complete ring or a whole number of
// warm passes. TLB conflicts recur on every pass for every shared index.
fn traversal(case: Case, v: Variant, passes: usize, cold: bool) -> Counters {
    let n = case.pages;
    let mut c = Counters::default();
    let upgrades = if cold && case.kind == FirstWrite {
        if case.leaf_kib == 4 { n } else { 1 }
    } else {
        0
    };
    c.paging.upgrades = upgrades as u32;
    if v.backend.is_shadow() {
        let large = v.large && case.leaf_kib > 4;
        let regions = if case.kind == Sparse {
            n
        } else {
            n.div_ceil(512)
        };
        // Regions are visited in increasing order on sparse sweeps.
        // Count a PDPT, one directory per GiB and one table per 2 MiB
        // unless the data is mapped directly by a large directory entry.
        let required = |k: usize| {
            let dirs = 1 + (k - 1) * case.stride / (512 * 512);
            1 + dirs + if large { 0 } else { k }
        };
        c.paging.peak_pages = required(regions).min(SHADOW_TABLES) as u32;
        let mut missing = 0;
        while required(regions - missing) > SHADOW_TABLES {
            missing += 1;
        }
        c.paging.fallbacks = (missing * passes) as u32;
        if cold {
            c.refills = if large { regions } else { n };
            if large {
                c.paging.large = regions as u32;
            }
        }
        c.refills += upgrades + (passes - usize::from(cold)) * missing;
        c.faults = c.refills;
    } else {
        let entries = v.backend.entries();
        let conflicts = if case.stride == 512 {
            n
        } else {
            (2 * n.saturating_sub(entries)).min(n)
        };
        c.refills = usize::from(cold) * n + upgrades + (passes - usize::from(cold)) * conflicts;
    }
    c
}

fn transition(case: Case, v: Variant, count: usize, cut: bool) -> Counters {
    let flush = case.kind != Read;
    let invalidations = if flush { count } else { 0 };
    let refills = if cut { 0 } else { invalidations };
    let shadow = v.backend.is_shadow();
    Counters {
        refills,
        faults: if shadow { refills } else { 0 },
        translations: if flush && !cut {
            // Each invalidation loses the load, its optional back edge,
            // and the XOR/jump. The very first CSR was already translated.
            count * (3 + usize::from(case.loads > 1)) - 1
        } else {
            0
        },
        paging: PagingStats {
            invalidations: invalidations as u32,
            reloads: if shadow { invalidations as u32 } else { 0 },
            large: if v.large { refills as u32 } else { 0 },
            peak_pages: if v.large {
                2
            } else if shadow {
                3
            } else {
                0
            },
            ..Default::default()
        },
    }
}

struct Batch {
    phase: &'static str,
    unit: &'static str,
    operations: usize,
    blocks: usize,
    expected: Counters,
    sum: u64,
}

fn prepare(m: &mut Machine, p: &Program, blocks: usize) -> Result<(), String> {
    m.ctx().x = p.regs;
    m.vm.prepare(p.image.entry, blocks as u32)
}

fn pilot(m: &mut Machine, p: &Program, blocks: usize) -> Result<(), String> {
    prepare(m, p, blocks)?;
    if m.execute(BLOCK_WORDS)? != Stop::Budget || m.ctx().exec.key != p.image.entry {
        return Err("priming loop did not finish".into());
    }
    Ok(())
}

fn measure(m: &mut Machine, p: &Program, batch: Batch) -> Result<(Sample, State), String> {
    let Batch {
        phase,
        unit,
        operations,
        blocks,
        expected,
        sum,
    } = batch;
    prepare(m, p, blocks)?;
    let c = m.ctx();
    c.paging = PagingStats {
        peak_pages: if c.exec.tlb_mask == 0 {
            c.shadow_pages as u32
        } else {
            0
        },
        ..Default::default()
    };
    let translations = m.translations;
    let returns = m.returns;
    let bytes = m.vm.code_bytes;
    let start = Instant::now();
    let stop = m.execute(BLOCK_WORDS)?;
    let ns = start.elapsed().as_nanos() as u64;
    let c = m.ctx();
    let cut = phase == "single";
    let next = p.image.entry + if cut { 4 } else { 0 };
    let root = if cut && p.case.kind == Switch {
        ROOT_B
    } else {
        ROOT_A
    };
    if stop != Stop::Budget
        || c.exec.key != next
        || c.exec.left != 0
        || c.sys.satp != root
        || c.sys.user != u32::from(p.case.user)
        || c.x[12] != sum
        || c.x[10] != p.regs[10]
        || (p.case.kind.transition() && !cut && (c.x[16] != 17 || c.x[13] != p.regs[13]))
    {
        return Err(format!(
            "{phase}: {stop:?} PC={:#x} sys={:?} expected sum={sum:#x} regs={:x?}",
            c.exec.key, c.sys, c.x
        ));
    }
    let counts = Counters {
        refills: c.exec.refills as usize,
        faults: c.exec.faults as usize,
        paging: c.paging,
        translations: m.translations - translations,
    };
    let returns = m.returns - returns;
    if counts != expected || returns != counts.translations + 1 || m.vm.cache.flushes != 0 {
        return Err(format!(
            "{phase}: {counts:?} expected {expected:?}, {returns} returns, {} flushes",
            m.vm.cache.flushes
        ));
    }
    p.verify_data(m.vm.ram())?;
    Ok((
        Sample {
            phase,
            unit,
            operations,
            ns,
            blocks,
            counts,
            bytes: m.vm.code_bytes - bytes,
            setup_bytes: bytes,
            returns,
        },
        State::read(m),
    ))
}

fn trial(p: &Program, v: Variant) -> Result<Vec<(Sample, State)>, String> {
    let mut m = Machine::new(&p.image, v.backend)?;
    let case = p.case;
    let pc = p.image.entry;
    let sys = System {
        satp: ROOT_A,
        user: case.user.into(),
        ..Default::default()
    };
    m.ctx().sys = sys;
    m.ctx().large_pages = v.large.into();
    let mut samples = Vec::new();
    match case.kind {
        Empty | Arithmetic => {
            pilot(&mut m, p, 1)?;
            let blocks = if case.kind == Empty { 0 } else { WARM };
            let mut expected = Counters::default();
            expected.paging.peak_pages = u32::from(v.backend.is_shadow());
            samples.push(measure(
                &mut m,
                p,
                Batch {
                    phase: "control",
                    unit: if blocks == 0 { "return" } else { "iteration" },
                    operations: blocks.max(1),
                    blocks,
                    expected,
                    sum: blocks as u64,
                },
            )?);
        }
        kind if kind.transition() => {
            let blocks = case.loads + 2;
            pilot(&mut m, p, 2 * blocks)?;
            m.prime(pc)?;
            if case.loads == 1 {
                // Stop immediately after the CSR, before the next dispatch
                // miss. Resume and check B, then complete the pair under A.
                samples.push(measure(
                    &mut m,
                    p,
                    Batch {
                        phase: "single",
                        unit: "instruction",
                        operations: 1,
                        blocks: 1,
                        expected: transition(case, v, 1, true),
                        sum: 0,
                    },
                )?);
                m.ctx().exec.left = (2 * blocks - 1) as u32;
                m.vm.resume()?;
                if m.execute(BLOCK_WORDS)? != Stop::Budget
                    || m.ctx().exec.key != pc
                    || m.ctx().x[12] != 2 * p.sum
                    || m.ctx().sys.satp != ROOT_A
                {
                    return Err("wrong data after single invalidation".into());
                }
                m.prime(pc)?;
            }
            samples.push(measure(
                &mut m,
                p,
                Batch {
                    phase: "session",
                    unit: "iteration",
                    operations: SWITCHES,
                    blocks: SWITCHES * blocks,
                    expected: transition(case, v, SWITCHES, false),
                    sum: p.sum * (SWITCHES * case.loads) as u64,
                },
            )?);
        }
        _ => {
            let blocks = case.pages + usize::from(case.kind == Sparse);
            pilot(&mut m, p, blocks)?;
            p.verify_data(m.vm.ram())?;
            // Start S-mode at the dedicated fence while stopped. It
            // discards all pilot code and data before restoring the image.
            m.ctx().sys.user = 0;
            m.vm.prepare(RESET, 1)?;
            if m.execute(BLOCK_WORDS)? != Stop::Budget
                || m.ctx().exec.key != RESET + 4
                || m.ctx().paging.invalidations != 1
                || m.ctx().shadow_pages != 1
            {
                return Err("could not clear pilot mappings".into());
            }
            m.vm.ram()
                .copy_from_slice(object::pod::bytes_of_slice(&p.image.ram));
            m.ctx().sys = sys;
            m.prime(pc)?;
            if case.kind == Sparse {
                m.prime(pc + 16)?;
            }
            for (phase, passes) in [("cold", 1), ("warm", WARM.div_ceil(case.pages))] {
                samples.push(measure(
                    &mut m,
                    p,
                    Batch {
                        phase,
                        unit: "access",
                        operations: passes
                            * case.pages
                            * if case.kind == FirstWrite { 2 } else { 1 },
                        blocks: blocks * passes,
                        expected: traversal(case, v, passes, phase == "cold"),
                        sum: p.sum.wrapping_mul(passes as u64),
                    },
                )?);
            }
        }
    }
    Ok(samples)
}

pub fn run(quick: bool) -> Result<(), String> {
    if !quick && env!("MISA_PROFILE") != "release" {
        return Err(
            "use cargo run --locked --release -- bench rv64 for reference measurements".into(),
        );
    }
    let rounds = if quick { 3 } else { 11 };
    let cases = workload::cases(quick);
    let mut report = report::Report::new(rounds, quick, cases.len())?;
    for (i, &case) in cases.iter().enumerate() {
        eprintln!("case {}/{} {case:?}", i + 1, cases.len());
        let program = Program::new(case);
        let mut measurements: [Vec<Vec<Sample>>; VARIANTS] = std::array::from_fn(|_| Vec::new());
        for round in 0..=rounds {
            let mut first = None;
            for order in 0..VARIANTS {
                let index = (order + round + i) % VARIANTS;
                let v = CONFIGS[index];
                let label = format!("{case:?} {} round {round}", v.name());
                let (samples, states): (Vec<_>, Vec<_>) = trial(&program, v)
                    .map_err(|e| format!("{label}: {e}"))?
                    .into_iter()
                    .unzip();
                if let Some(reference) = &first {
                    if reference != &states {
                        return Err(format!("{label}: architectural state or RAM mismatch"));
                    }
                } else {
                    first = Some(states);
                }
                if round != 0 {
                    report.record(case, v, round, order, &samples);
                    measurements[index].push(samples);
                }
            }
        }
        report.summarize(case, &measurements);
    }
    report.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rv64::reference::Reference;

    fn oracle(p: &Program) -> Reference {
        let mut r = Reference::new(&p.image);
        r.sys.satp = ROOT_A;
        r.sys.user = p.case.user.into();
        r.x = p.regs;
        let case = p.case;
        let (passes, sum) = match case.kind {
            Empty => (0, 0),
            Arithmetic => (WARM, WARM as u64),
            k if k.transition() => (SWITCHES, p.sum * (SWITCHES * case.loads) as u64),
            _ => (case.pages, p.sum),
        };
        for _ in 0..passes {
            for n in 1..=16_384 {
                r.step().unwrap();
                if r.pc == p.image.entry {
                    break;
                }
                assert!(n < 16_384, "{case:?} did not loop");
            }
        }
        assert_eq!(r.x[12], sum, "{case:?}");
        assert_eq!(r.sys.satp, ROOT_A);
        p.verify_data(object::pod::bytes_of_slice(&r.ram)).unwrap();
        r
    }

    #[test]
    fn every_workload_runs_in_the_independent_interpreter() {
        for case in workload::cases(false) {
            oracle(&Program::new(case));
        }
    }

    #[test]
    #[ignore = "requires an active WHP hypervisor"]
    fn paging_capacity_upgrades_and_real_switches_match_the_interpreter() {
        let _guard = crate::machine::WHP
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for case in workload::cases(false).into_iter().filter(|c| match c.kind {
            FirstWrite => c.user,
            Sequential => c.user && matches!(c.pages, 512 | 1025),
            Sparse => c.stride == 513 && matches!(c.pages, 2043 | 2044 | 2048),
            Switch => true,
            _ => false,
        }) {
            let p = Program::new(case);
            let r = oracle(&p);
            for v in CONFIGS {
                let samples = trial(&p, v).unwrap();
                let (_, state) = samples
                    .iter()
                    .find(|(s, _)| matches!(s.phase, "cold" | "session"))
                    .unwrap();
                assert_eq!(
                    (state.pc, state.sys, state.x),
                    (r.pc, r.sys, r.x),
                    "{case:?} {}",
                    v.name()
                );
                assert!(
                    state.ram == object::pod::bytes_of_slice(&r.ram),
                    "{case:?} {}",
                    v.name()
                );
            }
        }
    }
}
