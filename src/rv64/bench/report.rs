use super::*;
use crate::bench::{host_info, stats::quartiles};
use std::{fmt::Write, fs, path::PathBuf};

pub(super) struct Report {
    dir: PathBuf,
    host: Vec<u8>,
    raw: String,
    summary: String,
    comparison: String,
    trials: usize,
}

impl Case {
    fn fields(self, s: &Sample) -> String {
        let mode = if self.user { "U" } else { "S" };
        let aliases = self.kind == Sparse || self.pages > 512;
        format!(
            "{},{mode},{},{},{},{},{aliases},{},{}",
            self.kind.name(),
            self.leaf_kib,
            self.pages,
            self.stride,
            self.loads,
            s.phase,
            s.unit
        )
    }
}

impl Report {
    pub fn new(rounds: usize, quick: bool, cases: usize) -> Result<Self, String> {
        let mut dir = PathBuf::from("target/misa-bench/rv64");
        if quick {
            dir.push("quick");
        }
        let host = host_info(
            rounds,
            quick,
            &format!(
                "arch = 'rv64'
            ram_bytes = {RAM_SIZE}
            shadow_pool_bytes = {SHADOW_SIZE}
            seed = '0x{:08X}'
            cases = {cases}
            variants = @('shadow','shadow-2m','tlb64','tlb256','tlb1024')
            warm_min_visits = {WARM}
            switches = {SWITCHES}",
                workload::SEED
            ),
        )?;
        let key = "workload,mode,leaf_kib,pages,stride_pages,loads,aliases,phase,unit";
        let raw = format!(
            "{key},variant,round,order,operations,elapsed_ns,blocks,refills,local_faults,large_installations,upgrades,peak_pool_pages,fallbacks,invalidations,cr3_reloads,translations,code_bytes,prior_code_bytes,cache_flushes,whp_returns\n"
        );
        let summary = format!(
            "{key},variant,rounds,q1_ns,median_ns,q3_ns,paired_q1_ns,paired_median_ns,paired_q3_ns,reduction_pct,wins\n"
        );
        let label = if quick {
            "Quick verification"
        } else {
            "Reference comparison"
        };
        let comparison = format!(
            "# RV64 Sv39 paging — {label}\n\nMedians in ns per indicated unit over {rounds} rounds. One checked warm-up is excluded. The summary pairs each variant with shadow in the same round. Negative differences favor the variant.\n\nU uses low addresses and S uses high addresses. Sparse strides are in 4 KiB pages. Sparse and >512-page cases reuse physical frames. Single timings stop before the next fetch. Session iterations include the indicated loads and all retranslation.\n\n| Workload | Mode | Leaf KiB | Pages | Stride | Loads | Phase | Unit | Shadow | Shadow 2 MiB | TLB64 | TLB256 | TLB1024 |\n|---|---|---:|---:|---:|---:|---|---|---:|---:|---:|---:|---:|\n"
        );
        Ok(Self {
            dir,
            host,
            raw,
            summary,
            comparison,
            trials: cases * rounds * VARIANTS,
        })
    }

    pub fn record(
        &mut self,
        case: Case,
        v: Variant,
        round: usize,
        order: usize,
        samples: &[Sample],
    ) {
        for s in samples {
            let c = &s.counts;
            let p = c.paging;
            writeln!(
                self.raw,
                "{},{},{round},{order},{},{},{},{},{},{},{},{},{},{},{},{},{},{},0,{}",
                case.fields(s),
                v.name(),
                s.operations,
                s.ns,
                s.blocks,
                c.refills,
                c.faults,
                p.large,
                p.upgrades,
                p.peak_pages,
                p.fallbacks,
                p.invalidations,
                p.reloads,
                c.translations,
                s.bytes,
                s.setup_bytes,
                s.returns
            )
            .unwrap();
        }
    }

    pub fn summarize(&mut self, case: Case, results: &[Vec<Vec<Sample>>; VARIANTS]) {
        for (phase, s) in results[0][0].iter().enumerate() {
            write!(
                self.comparison,
                "| {} | {} | {} | {} | {} | {} | {} | {} |",
                case.kind.name(),
                if case.user { "U" } else { "S" },
                case.leaf_kib,
                case.pages,
                case.stride,
                case.loads,
                s.phase,
                s.unit
            )
            .unwrap();
            let times = results
                .each_ref()
                .map(|trials| trials.iter().map(|t| t[phase].time()).collect::<Vec<_>>());
            let baseline = quartiles(times[0].iter().copied()).median;
            for (v, t) in CONFIGS.iter().zip(&times) {
                let q = quartiles(t.iter().copied());
                let pairs = t.iter().zip(&times[0]).map(|(a, b)| a - b);
                let wins = pairs.clone().filter(|&d| d < 0.).count();
                let d = quartiles(pairs);
                writeln!(
                    self.summary,
                    "{},{},{},{:.6},{:.6},{:.6},{:.6},{:.6},{:.6},{:.4},{wins}",
                    case.fields(s),
                    v.name(),
                    t.len(),
                    q.low,
                    q.median,
                    q.high,
                    d.low,
                    d.median,
                    d.high,
                    100. * (1. - q.median / baseline)
                )
                .unwrap();
                write!(self.comparison, " {:.2} |", q.median).unwrap();
            }
            self.comparison.push('\n');
        }
    }

    pub fn finish(self) -> Result<(), String> {
        fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        for (name, bytes) in [
            ("host.json", self.host.as_slice()),
            ("samples.csv", self.raw.as_bytes()),
            ("summary.csv", self.summary.as_bytes()),
            ("comparison.md", self.comparison.as_bytes()),
        ] {
            fs::write(self.dir.join(name), bytes).map_err(|e| format!("{name}: {e}"))?;
        }
        println!(
            "Verified {} measured trials. Results in {}",
            self.trials,
            self.dir.display()
        );
        Ok(())
    }
}
