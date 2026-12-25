# Misa v0.1.1 — When does shadow paging pay off?

**Reuse and TLB capacity both matter.** On this Ryzen 7 4800H, a shuffled
512-page traversal switched from a software TLB win to a shadow win between
16 and 64 loads per mapping for the 64- and 256-entry TLBs. The 1,024-entry
TLB held the entire working set. Against it, shadow needed between 64 and
256 loads per mapping. With repeated remaps, **all three software TLBs won
every tested interval**, even at 1,048,576 loads between fences.

**Next experiment** — track which 4 KiB shadow leaf tables received entries
and clear only those tables on a global fence. Keep the CR3 reload and rerun
the sweep to check the cost of tracking on refills. The current implementation
clears 8 MiB even when the guest changes one mapping.

[Raw samples](samples.csv) · [Host and run parameters](host.json) · [Workloads](../../src/bench/workload.rs) · [Statistics](../../src/bench/stats.rs)

## What changes the winner?

The table gives median nanoseconds per target load, including loop execution
and one WHP return per batch. Each row starts with empty mappings. The guest
follows the same seeded cycle of 512 pages on every pass.

| Loads per mapping | Shadow | TLB 64 | TLB 256 | TLB 1,024 |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 267.97 | 32.23 | 31.64 | 31.84 |
| 4 | 75.05 | 22.02 | 21.83 | 17.53 |
| 16 | 26.73 | 19.45 | 19.45 | 14.06 |
| 64 | 14.95 | 19.10 | 19.38 | 13.37 |
| 256 | 11.54 | 19.30 | 18.95 | 13.08 |
| 1,024 | 10.84 | 19.10 | 19.11 | 13.11 |
| 4,096 | 10.60 | 19.24 | 19.13 | 13.20 |

At 64 passes the guest made 32,768 loads. Shadow took 512 local page faults.
The two smaller TLBs refilled on every load. The largest refilled just 512
times. All four returned to Windows once. At 256 passes, the shadow median
was 11.54 ns/load (middle 50% from 11.44 to 11.85), against 13.08 ns/load
(12.98 to 13.99) for the largest TLB.

First writes cost more to amortize. After a read of a clean writable page,
the next store needs a second translation to set D. With 64 pages, the
cold load/store loop still favored all three software TLBs at 256 passes.
At 1,024 passes the comparison was inconclusive. Shadow won at 4,096.

### Warm mappings

These are medians in ns per target access. Each cell pools 77 warm samples
across the seven preceding cold lengths. Warm traversals cover at least
65,536 page visits and always finish a whole cycle. A working set larger
than the TLB can still cause capacity misses on a warm traversal.

| Workload | Pages | Shadow | TLB 64 | TLB 256 | TLB 1,024 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Sequential reads | 64 | 3.19 | 4.34 | 4.34 | 4.34 |
| Sequential reads | 512 | 5.29 | 16.02 | 16.01 | 6.30 |
| Shuffled reads | 512 | 10.47 | 18.92 | 18.91 | 13.05 |
| Shuffled reads | 960 | 11.16 | 19.59 | 19.62 | 13.81 |
| Load + store, D already set | 512 | 2.85 | 8.46 | 8.46 | 3.28 |

Classifying each preceding cold length separately, shadow won 546 of the
567 warm traversal comparisons. The other 21 were inconclusive. This counts
the sampled grid equally and does not predict an application-wide speedup.

## Invalidation and remapping

Each remap changes one PTE through a writable alias, executes
`SFENCE.VMA x0, x0` and reads the new page. The guest alternates between
pages containing 42 and 0 for 16 remaps. Each batch has 16 PTE stores,
16 fences and 32 refills. The table includes the stores and fences in
elapsed time and divides by 16. Values are median **µs per remap** for
the cold phase, including the indicated loads.

| Loads between fences | Shadow | TLB 64 | TLB 256 | TLB 1,024 |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 855.54 | 0.29 | 0.30 | 0.39 |
| 16 | 893.82 | 0.36 | 0.37 | 0.46 |
| 256 | 865.06 | 1.15 | 1.15 | 1.25 |
| 4,096 | 871.66 | 13.78 | 13.69 | 13.79 |
| 65,536 | 1,068.12 | 220.78 | 221.61 | 221.39 |
| 1,048,576 | 3,945.13 | 3,492.21 | 3,485.39 | 3,515.82 |

The warm phase repeats the same 16 changes, with the same winners. The
largest tested interval still cost 3.76 ns per target load on shadow and
3.32–3.35 ns on software in the cold phase. No remap crossover was observed.

### Isolating the clear

The controls use 64 iterations of a data-free countdown. The clear-only
control emits the same `rep stosq` sequence as a fence before each countdown
step, omitting the CR3 reload and fence counter. Values are warm median
**ns per iteration**, including the loop and a share of the return cost.

| Control | Shadow, 8 MiB | TLB 64, 1 KiB | TLB 256, 4 KiB | TLB 1,024, 16 KiB |
| --- | ---: | ---: | ---: | ---: |
| Countdown only | 57.8 | 57.8 | 59.4 | 57.8 |
| Clear only | 880,002 | 95.3 | 103.1 | 193.8 |
| Complete fence | 863,844 | 95.3 | 101.6 | 193.8 |

The shadow clear's middle 50% spans 856–920 µs. The full fence spans
845–880 µs. The overlap precludes a separate estimate of CR3 reload cost.
The clear alone accounts for the scale of the remap penalty.

## Cold crossover intervals

Read each sequence left to right for **1, 4, 16, 64, 256, 1,024 and 4,096
passes**. Each pass touches every page once. `T` favors the named software
TLB, `S` favors shadow and `?` is inconclusive. Brackets give the last
software win and the first shadow win, in passes. For example, `TTTT?SS`
bounds the crossover between 64 and 1,024 passes. The sweep cannot locate
it more precisely. For one page, all three workloads ended inconclusively.

### Sequential reads · one load per mapping per pass

| Pages | tlb64 | tlb256 | tlb1024 |
| ---: | --- | --- | --- |
| 1 | `TTTTTT?` | `TTTTTT?` | `TTTTTT?` |
| 32 | `TTTTTSS` [256–1024] | `TTTTTSS` [256–1024] | `TTTTTSS` [256–1024] |
| 64 | `TTTT?SS` [64–1024] | `TTTTSSS` [64–256] | `TTTT?SS` [64–1024] |
| 65 | `TTTTSSS` [64–256] | `TTTT?SS` [64–1024] | `TTTTSSS` [64–256] |
| 128 | `TTTSSSS` [16–64] | `TTTT?SS` [64–1024] | `TTTT?SS` [64–1024] |
| 256 | `TTTSSSS` [16–64] | `TTTT?SS` [64–1024] | `TTTT?SS` [64–1024] |
| 257 | `TTTSSSS` [16–64] | `TTTTSSS` [64–256] | `TTTT?SS` [64–1024] |
| 512 | `TTTSSSS` [16–64] | `TTTSSSS` [16–64] | `TTTT?SS` [64–1024] |
| 960 | `TTTSSSS` [16–64] | `TTTSSSS` [16–64] | `TTTT??S` [64–4096] |

### Shuffled reads · one load per mapping per pass

| Pages | tlb64 | tlb256 | tlb1024 |
| ---: | --- | --- | --- |
| 1 | `TTTTTT?` | `TTTTTT?` | `TTTTTT?` |
| 32 | `TTTTSSS` [64–256] | `TTTTSSS` [64–256] | `TTTTSSS` [64–256] |
| 64 | `TTTTSSS` [64–256] | `TTTTSSS` [64–256] | `TTTTSSS` [64–256] |
| 65 | `TTTTSSS` [64–256] | `TTTTSSS` [64–256] | `TTTTSSS` [64–256] |
| 128 | `TTTSSSS` [16–64] | `TTTTSSS` [64–256] | `TTTTSSS` [64–256] |
| 256 | `TTTSSSS` [16–64] | `TTTTSSS` [64–256] | `TTTTSSS` [64–256] |
| 257 | `TTTSSSS` [16–64] | `TTT?SSS` [16–256] | `TTTTSSS` [64–256] |
| 512 | `TTTSSSS` [16–64] | `TTTSSSS` [16–64] | `TTTTSSS` [64–256] |
| 960 | `TTTSSSS` [16–64] | `TTTSSSS` [16–64] | `TTTT?SS` [64–1024] |

### First writes · two accesses per mapping per pass

Double the pass bounds to get accesses per mapping. Each visit loads the
next address and stores it into the adjacent word.

| Pages | tlb64 | tlb256 | tlb1024 |
| ---: | --- | --- | --- |
| 1 | `TTTTTT?` | `TTTTTT?` | `TTTTTT?` |
| 32 | `TTTTTSS` [256–1024] | `TTTTTSS` [256–1024] | `TTTTTSS` [256–1024] |
| 64 | `TTTTT?S` [256–4096] | `TTTTT?S` [256–4096] | `TTTTT?S` [256–4096] |
| 65 | `TTTTTSS` [256–1024] | `TTTTT?S` [256–4096] | `TTTTT?S` [256–4096] |
| 128 | `TTTSSSS` [16–64] | `TTTTTS?` [256–1024] | `TTTTTSS` [256–1024] |
| 256 | `TTTSSSS` [16–64] | `TTTTTSS` [256–1024] | `TTTTTSS` [256–1024] |
| 257 | `TTTSSSS` [16–64] | `TTTTTSS` [256–1024] | `TTTTTSS` [256–1024] |
| 512 | `TTTSSSS` [16–64] | `TTTSSSS` [16–64] | `TTTTT?S` [256–4096] |
| 960 | `TTTSSSS` [16–64] | `TTTSSSS` [16–64] | `TTTTT?S` [256–4096] |

## Reproduction and interpretation

Run `cargo run --release -- bench` from the repository root on x64 Windows
with WHP active. This run used Windows build 26300.10251, Rust 1.100.1,
one virtual processor, 4 MiB of RV32 RAM and seed `0x4D495341`. The 960
distinct data pages fit in the 1,024-entry control without aliasing.
Both traversal orders use dependent loads, with sequential or shuffled
links in the first word of each page.

- **Sampling.** Each of 199 cases runs one discarded round and 11 measured
  rounds. Backend order rotates by case and round. The 8,756 independent
  partition trials produce 17,512 rows. Pair cold and warm rows by workload,
  pages, reuse, backend and round. Shared setup fields appear on both rows.
- **Startup and translation.** Host `Instant` times partition creation through
  guest setup, then compilation and installation of workload blocks.
  The control and traversal code is cached before timing execution. The
  separate reset block is excluded from workload translation counts.
- **Cold mappings.** An untimed pilot touches the backing pages. A guest
  fence clears mappings, then the host restores data and clean PTEs. This
  keeps WHP first-touch costs out of the traversal measurements. Data-free
  controls prime only the terminal block, so their first phase includes
  first touches of the cleared tables.
- **Warm mappings.** Restore CPU inputs and counters while retaining mappings
  and PTE state. The `reuse` column identifies the preceding cold length.
  Use `steps` and `target_accesses` for actual phase counts. Remap and
  control loops retain their original lengths.
- **Validation.** Each phase times one synchronous WHP run through `EBREAK`.
  Unexpected exits, traps, bad checksums, PTEs, memory, block counts,
  refills, faults or invalidations fail the run. Timing includes dispatch
  and the WHP return. The counter cannot observe internal hypervisor work.

### Host costs

Medians across 2,189 trials per backend, in µs. Each startup and translation
is counted once. The empty run measures a cached `EBREAK` with no data access.

| Phase | Shadow | TLB 64 | TLB 256 | TLB 1,024 |
| --- | ---: | ---: | ---: | ---: |
| Startup | 1,134.3 | 1,157.7 | 1,147.2 | 1,136.5 |
| Translation | 7.1 | 8.3 | 8.2 | 8.1 |
| Empty return, cold (11 runs) | 3.9 | 4.0 | 4.0 | 4.0 |
| Empty return, warm (11 runs) | 3.7 | 3.6 | 3.6 | 3.6 |

### Decision rule

Divide `elapsed_ns` by `target_accesses`, or by iterations for controls.
For each software TLB subtract its time from shadow's in the same round.
Compute the 25th, 50th and 75th percentiles by linear interpolation at
`(n - 1) × p`. A win requires disjoint interquartile ranges and the middle
50% of paired differences entirely beyond the empty-run noise floor in
the same direction. The floor is the largest empty-run IQR across backends
(1,100 ns cold and 300 ns warm) divided by the same count. No overhead is
subtracted. This descriptive rule leaves close comparisons inconclusive.

The generated `target/misa-bench/summary.csv` contains execution quartiles and
paired difference quartiles for a new run. These short synthetic loops measure one
host under its current scheduling and power conditions. Different CPUs,
page layouts and instruction mixes may change the crossover.
