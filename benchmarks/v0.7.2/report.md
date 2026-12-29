# Misa v0.7.2 — Profile-guided ARM register selection

**Keep the current memory-backed defaults.** On this Ryzen 7 4800H,
registers selected from a Rust statistics loop helped some workloads and
slowed others. None of the three guided plans consistently beat both
memory-backed registers and the same-sized fixed plan across the two
held-out Rust programs on shadow and TLB256.

[Training counts](training.csv) · [Raw samples](samples.csv) ·
[Quartiles and paired differences](summary.csv) · [Host](host.json)

## What the profile selected

The [interpreter](../../src/arm/reference.rs) ran one
[training program](../../tests/fixtures/arm-reg-train.rs) before any
evaluation. It computed a sum, sum of squares, minimum, maximum and
threshold count over 32,768 inputs. Each executed read or write of
r0–r14 contributed one point. Lower register numbers won ties. The
[benchmark](../../src/arm/measure/guided.rs) froze this order for every
workload, backend and round. Quick and full runs produced byte-identical
training counts.

| Plan | Guest registers in binding order | Volatile bindings |
| --- | --- | ---: |
| guided4 | r7, r5, r6, r4 | 0 |
| guided6 | r7, r5, r6, r4, r1, r0 | 1 |
| guided8 | r7, r5, r6, r4, r1, r0, r3, r12 | 3 |

The compiler kept the current input in r7. The interpreter counted 229,550
accesses to r7, followed by 131,075 each to r5 and r6. Just one access
separated fourth-place r4 from fifth-place r1. The fixed plans bind
consecutive registers starting at r0. Both use the same
[host register order](../../src/execution.rs), with five nonvolatile
slots followed by R9D, R10D and R11D.

## Warm compiled programs

The [filter](../../tests/fixtures/arm-reg-filter.rs) updates four integer
low-pass filters. The [stride loop](../../tests/fixtures/arm-reg-stride.rs)
reads, updates and writes one word per page across 512 pages. Both run
32,768 iterations. The table gives median nanoseconds per iteration over
11 rounds. Each warm run completed with one WHP return and zero translations.

| ELF | Backend | Memory | Fixed 4 | Guided 4 | Fixed 6 | Guided 6 | Fixed 8 | Guided 8 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Filter | Shadow | 6.20 | 5.95 | 5.94 | 6.25 | 6.20 | 6.17 | 5.95 |
| Filter | TLB256 | 6.18 | 6.18 | 6.03 | 5.94 | 6.18 | 5.75 | 5.99 |
| Stride | Shadow | 7.39 | 7.35 | 7.09 | 6.97 | 6.92 | 6.78 | 6.84 |
| Stride | TLB256 | 12.28 | 11.01 | 11.78 | 11.59 | 11.80 | 11.93 | 11.96 |

The recommendation uses **paired differences**. Subtract the control's
time from the guided time in the same round. For a plan to qualify, the
upper quartile must be below zero against both controls on every row.
Each cell below gives those two upper quartiles in ns/iteration, first
against memory and then against the matching fixed plan.

| ELF | Backend | Guided 4 | Guided 6 | Guided 8 |
| --- | --- | ---: | ---: | ---: |
| Filter | Shadow | +0.029 / +0.287 | +0.049 / +0.006 | **−0.194 / −0.185** |
| Filter | TLB256 | **−0.084 / −0.067** | +0.069 / +0.272 | −0.119 / +0.258 |
| Stride | Shadow | +0.031 / +0.209 | −0.368 / +0.026 | −0.468 / +0.133 |
| Stride | TLB256 | +0.455 / +1.135 | +1.723 / +0.940 | +0.311 / +0.645 |

Guided8 beat fixed8 on filter in all 11 shadow rounds and just two
TLB256 rounds. Guided4 beat fixed4 in ten TLB256 filter rounds and
one TLB256 stride round. Neither stride row had a plan that cleared both
comparisons. Small timing differences on this host warrant caution.

## Why the trace results vary

The ten [original traces](../../src/arm/traces.rs) stayed out of training.
All five [original controls](../arm-registers/report.md) ran alongside
the guided plans. The legacy 32-bit dispatcher supports flat traces only.
These warm medians use the same units as the ELF table.

| Trace | Backend | Memory | Fixed 4 | Guided 4 | Guided 6 | Guided 8 |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| chain | Shadow | 18.11 | 6.34 | 18.06 | 6.37 | 6.59 |
| chain | TLB256 | 18.58 | 6.37 | 18.01 | 6.34 | 6.59 |
| high | Shadow | 18.48 | 18.28 | 6.39 | 6.40 | 6.13 |
| high | TLB256 | 18.07 | 19.23 | 6.40 | 6.38 | 6.17 |
| shuffled | Shadow | 13.00 | 12.96 | 11.22 | 11.26 | 11.05 |
| shuffled | TLB256 | 16.16 | 14.76 | 12.86 | 12.56 | 14.82 |

Chain and high run identical dependent ADD/EOR operations on different
registers. Guided4 keeps high's r4/r5 in host registers and leaves
chain's r0/r1 in memory. It won all 22 high pairs against fixed4 and
lost all 22 chain pairs. Guided6 covers both pairs. Shuffled follows a
pointer in r7, which every guided plan pins.

## Register traffic and code size

The stride ELF illustrates the cost of extra bindings. Counts below cover
one warm execution. Code bytes include the entry and exit stubs and inline
refill paths. Register-file accesses count unpinned reads plus writes,
excluding entry loads, exit stores, spills, PC, flags and guest RAM.

| Plan | Register-file accesses | Shadow bytes | TLB256 bytes | TLB256 spills |
| --- | ---: | ---: | ---: | ---: |
| memory | 884,772 | 1,214 | 2,194 | 0 |
| fixed4 | 327,706 | 1,165 | 2,145 | 0 |
| guided4 | 655,390 | 1,215 | 2,195 | 0 |
| fixed6 | 98,325 | 1,162 | 2,254 | 32,771 |
| guided6 | 262,166 | 1,199 | 2,291 | 32,771 |
| fixed8 | 98,324 | 1,177 | 2,493 | 98,313 |
| guided8 | 131,090 | 1,203 | 2,519 | 98,313 |

Each logical spill has a matching reload. Multiply verified refills by
the number of volatile bindings. The shadow fault frame already preserves
those registers. Software refills emit explicit saves and restores.
Warm stride required zero shadow refills and 32,771 TLB256 refills.
On TLB256, fixed8 removed just one additional register-file access over
fixed6 while adding 65,542 spill/reload pairs.

## First execution and verification

Cold ELF medians below are **microseconds per complete program**. The
interval starts at first entry and ends at the result. It includes five
demand translations, six WHP returns, initially empty data mappings and
first touches of WHP backing pages. Partition creation, image setup and
correctness checks are outside the timer. Cold stride touched 515 pages
on shadow and required 32,772 software refills on TLB256.

| ELF | Backend | Memory | Fixed 4 | Guided 4 | Fixed 6 | Guided 6 | Fixed 8 | Guided 8 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Filter | Shadow | 439.9 | 454.7 | 439.9 | 438.4 | 437.4 | 440.8 | 432.4 |
| Filter | TLB256 | 410.8 | 408.1 | 405.2 | 406.9 | 405.8 | 399.1 | 402.1 |
| Stride | Shadow | 4,275.1 | 4,402.9 | 4,390.9 | 4,366.9 | 4,299.8 | 4,310.5 | 4,328.6 |
| Stride | TLB256 | 4,221.1 | 4,198.7 | 4,281.5 | 4,234.9 | 4,258.4 | 4,197.4 | 4,275.4 |

Each trial uses a fresh partition. The warm phase restores registers,
RAM and the block budget while retaining mappings and generated code.
Traces pretranslate their blocks and prime the terminal block outside
the timer. Both trace phases time one VP run over 65,536 iterations,
except the empty control, which times one terminal block.

The benchmark alternates backend order and rotates variants each round.
After one discarded warm-up round, 2,068 measured trials produced 4,136
samples. All 4,512 phases including warm-ups matched the interpreter on
registers, NZCVQ, PC and mode, exit, block budget, fault and refill
counters and all 4 MiB of RAM. Filter returned `0x0008656e` and stride
returned `0xf0d0b260`. Both executed 32,771 blocks. These results cover
one host and two compiled evaluation programs. Linux performance remains
unmeasured for the guided plans.

## Reproduction

Run from the repository root on x64 Windows with WHP active.
The three ARM ELFs are included. To rebuild them, follow the
[fixture instructions](../../README.md#rebuild-the-examples).

```powershell
cargo run --locked --release -- bench arm --profile-guided
```

Add `--quick` for three measured rounds and 4,096 trace iterations.
Training and ELF iteration counts stay fixed. Outputs go to
`target/misa-bench/arm/profile-guided/` or its `quick/` subdirectory.
Raw elapsed times are nanoseconds per phase. Summary times are
nanoseconds per iteration, with quartiles interpolated at `(n - 1) × p`.
