use super::{
    Backend, Trial,
    workload::{Case, Kind},
};
use std::fmt::Write;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Quartiles {
    low: f64,
    median: f64,
    high: f64,
}

// Linear interpolation at (n - 1) * p, including for the three-round smoke run.
fn quartiles(xs: impl Iterator<Item = f64>) -> Quartiles {
    let mut xs: Vec<_> = xs.collect();
    xs.sort_by(f64::total_cmp);
    let quantile = |q: usize| {
        let k = (xs.len() - 1) * q;
        let lo = xs[k / 4];
        let hi = xs[k.div_ceil(4)];
        lo + (hi - lo) * (k % 4) as f64 / 4.0
    };
    Quartiles {
        low: quantile(1),
        median: quantile(2),
        high: quantile(3),
    }
}

// Positive paired difference means the software TLB was faster.
// Overlapping IQRs or a difference within empty-run noise are inconclusive.
fn verdict(shadow: Quartiles, tlb: Quartiles, diff: Quartiles, noise: f64) -> char {
    if shadow.low > tlb.high && diff.low > noise {
        'T'
    } else if shadow.high < tlb.low && diff.high < -noise {
        'S'
    } else {
        '?'
    }
}

pub(super) struct Summary {
    pub csv: String,
    noise: [f64; 2],
    results: Vec<(Case, [char; 3])>,
}

impl Summary {
    pub fn new() -> Self {
        Self {
            csv: String::from(
                "workload,pages,reuse,phase,backend,unit,q1_ns,median_ns,q3_ns,paired_q1_ns,paired_median_ns,paired_q3_ns,winner,median_startup_ns,median_translation_ns\n",
            ),
            noise: [0.; 2],
            results: vec![],
        }
    }

    pub fn add(&mut self, case: Case, samples: &[Vec<Trial>; 4]) {
        for phase in 0..2 {
            let b = samples[0][0].phases[phase].batch;
            let unit = if b.accesses > 0 {
                "target_access"
            } else if b.steps > 0 {
                "iteration"
            } else {
                "return"
            };
            let count = b.accesses.max(b.steps).max(1) as f64;
            let time = |t: &Trial| t.phases[phase].ns as f64 / count;
            let times = samples.each_ref().map(|ts| quartiles(ts.iter().map(time)));
            if case.kind == Kind::Empty {
                self.noise[phase] = times.iter().map(|t| t.high - t.low).fold(0., f64::max);
            }
            let mut winners = ['?'; 3];
            for (i, ts) in samples.iter().enumerate() {
                let t = times[i];
                let d = quartiles(samples[0].iter().zip(ts).map(|(a, b)| time(a) - time(b)));
                let winner = if i == 0 {
                    '-'
                } else {
                    winners[i - 1] = verdict(times[0], t, d, self.noise[phase] / count);
                    winners[i - 1]
                };
                let startup = quartiles(ts.iter().map(|t| t.startup_ns as f64));
                let translation = quartiles(ts.iter().map(|t| t.translation_ns as f64));
                writeln!(self.csv, "{},{},{},{},{},{unit},{:.6},{:.6},{:.6},{:.6},{:.6},{:.6},{winner},{:.0},{:.0}",
                    case.kind.name(),case.pages,case.reuse,if b.warm {"warm"} else {"cold"},
                    Backend::ALL[i].name(),t.low,t.median,t.high,d.low,d.median,d.high,
                    startup.median,translation.median).unwrap();
            }
            if !b.warm && b.accesses > 0 {
                self.results.push((case, winners));
            }
        }
    }

    pub fn markdown(&self) -> String {
        let mut out = format!(
            "# Cold-mapping comparison\n\nS means shadow won, T means the software TLB won, and ? means inconclusive.\nEach column reads left to right in the listed order. The bracket after each sequence gives the last T and first S when the ordering is consistent.\n\nThe largest empty-run IQR was {:.0} ns cold and {:.0} ns warm. See summary.csv for phase quartiles and paired differences.\n",
            self.noise[0], self.noise[1]
        );
        let mut rows = self.results.as_slice();
        let mut previous = None;
        while let Some((case, _)) = rows.first() {
            let n = rows
                .iter()
                .take_while(|(c, _)| c.kind == case.kind && c.pages == case.pages)
                .count();
            let group = &rows[..n];
            if previous != Some(case.kind) {
                let reuse: Vec<_> = group.iter().map(|(c, _)| c.reuse.to_string()).collect();
                let meaning = if case.kind == Kind::Remap {
                    "loads per remap"
                } else {
                    "passes"
                };
                writeln!(out,"\n## {}\n\nSweep in {meaning} — {}\n\n| Pages | tlb64 | tlb256 | tlb1024 |\n| ---: | --- | --- | --- |",case.kind.name(),reuse.join(", ")).unwrap();
                previous = Some(case.kind);
            }
            write!(out, "| {} |", case.pages).unwrap();
            for i in 0..3 {
                let sequence: String = group.iter().map(|(_, w)| w[i]).collect();
                write!(out, " `{sequence}`").unwrap();
                if let (Some(lo), Some(hi)) = (sequence.rfind('T'), sequence.find('S')) {
                    if lo < hi {
                        write!(out, " [{}–{}]", group[lo].0.reuse, group[hi].0.reuse).unwrap();
                    } else {
                        out.push_str(" mixed");
                    }
                }
                out.push_str(" |");
            }
            out.push('\n');
            rows = &rows[n..];
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quartiles_interpolate_unsorted_observations() {
        assert_eq!(
            quartiles([7., 1., 3.].into_iter()),
            Quartiles {
                low: 2.,
                median: 3.,
                high: 5.
            }
        );
        assert_eq!(
            quartiles((0..=10).rev().map(f64::from)),
            Quartiles {
                low: 2.5,
                median: 5.,
                high: 7.5
            }
        );
    }

    #[test]
    fn require_consistent_paired_differences_above_noise() {
        let fast = quartiles([1., 2., 3.].into_iter());
        let slow = quartiles([5., 6., 7.].into_iter());
        let positive = quartiles([4.; 3].into_iter());
        let negative = quartiles([-4.; 3].into_iter());
        assert_eq!(verdict(fast, slow, negative, 0.), 'S');
        assert_eq!(verdict(slow, fast, positive, 0.), 'T');
        assert_eq!(verdict(slow, fast, positive, 4.), '?');
        assert_eq!(verdict(fast, fast, positive, 0.), '?');
        assert_eq!(verdict(fast, slow, positive, 0.), '?');
    }
}
