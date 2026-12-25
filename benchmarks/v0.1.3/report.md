# Misa v0.1.3 — How much does selective shadow clearing save?

**A remap followed by one load took 0.94 µs with selective clearing and
889.03 µs with a full clear** on this Ryzen 7 4800H. That is a 948×
speedup for this particular loop. All three software TLBs were faster
still at short intervals. The crossover in favor of selective shadow
paging fell between **256 and 4,096 loads per remap** in both phases.

[Raw samples](samples.csv) · [Host and run parameters](host.json) ·
[Original comparison](../v0.1.1/report.md)

## Repeated remaps

Each batch alternates two guest physical pages holding 42 and 0. The guest
writes a PTE through a writable alias, executes `SFENCE.VMA x0, x0` and
reads the new mapping. The alias and the data address share one shadow
leaf table. Each batch has 16 PTE stores, 16 fences, 32 refills and one
return to Windows.

Median **µs per remap** in the cold phase, including all indicated loads.
Divide `elapsed_ns` by 16,000 to reproduce this table. The generated
summary instead reports ns per target load for this workload.

| Loads between fences | Selective | Full | TLB 64 | TLB 256 | TLB 1,024 |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 0.938 | 889.031 | 0.294 | 0.306 | 0.394 |
| 16 | 1.006 | 902.875 | 0.369 | 0.381 | 0.469 |
| 256 | 1.719 | 923.325 | 1.269 | 1.275 | 1.369 |
| 4,096 | 13.363 | 911.538 | 15.588 | 15.588 | 15.906 |
| 65,536 | 201.225 | 1,111.519 | 252.431 | 250.806 | 253.963 |
| 1,048,576 | 3,249.037 | 4,182.644 | 3,993.725 | 3,985.000 | 3,978.569 |

At one load, the middle 50% of selective times spanned 0.931–0.938 µs
versus 883.42–912.85 µs for full clearing. The median paired saving was
888.10 µs. At the longest interval the ratio of medians narrowed to
1.29×. Full clearing lost to every software TLB at every measured interval,
as in v0.1.1. The new comparison uses the full-clear control from this run.
No intermediate points were sampled between 256 and 4,096.

## How cost grows with the number of tables

Each x64 leaf table holds 512 entries covering 2 MiB of virtual addresses.
The [runtime](../../src/runtime.rs) marks a bit on every successful shadow
refill. A summary word identifies nonempty groups of 64 tables. On a global
fence the runtime visits the marked tables, zeros each 4 KiB once and
resets the bitmap. The JIT always reloads CR3. The benchmark-only
`shadow_full` variant uses an untracked fault handler and one contiguous
8 MiB clear.

Both sweeps load a word at successive 2 MiB intervals starting at zero.
The addresses alias the same read-only word through shared Sv32 page
tables. This lets the guest populate all 2,048 shadow tables with 4 MiB
of RAM. The stride maps to just one slot in the smaller software TLBs and
at most two slots in the largest. This sweep measures compulsory refills
and invalidation, with little physical data traffic.

- **Single fence** (`populated_fence`) populates the mappings outside the
  timer before each phase. It times one fence and one WHP return.
- **Loads and fence** (`refill_fence`) times 16 passes. Each pass loads
  one page per table and fences. Divide batch time by 16. The WHP return
  is amortized across the passes, so these columns cannot be subtracted
  from the single-fence columns to isolate refill cost.

Median **µs per fence**, cold phase. Both phases perform the same work.

| Populated tables | Single, selective | Single, full | Loads and fence, selective | Loads and fence, full |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 3.8 | 842.6 | 0.694 | 896.156 |
| 2 | 3.9 | 833.2 | 1.056 | 929.275 |
| 16 | 4.6 | 856.2 | 5.688 | 921.638 |
| 64 | 7.2 | 837.9 | 20.163 | 915.544 |
| 256 | 18.8 | 835.5 | 81.238 | 985.763 |
| 1,024 | 207.1 | 804.4 | 456.650 | 1,202.244 |
| 2,048 | 698.1 | 851.8 | 1,352.494 | 1,494.031 |

The single-table median of 3.8 µs is close to the 3.9 µs cold empty
return. At 2,048 tables both algorithms write 8 MiB. Selective clearing
still won on this host, with a paired saving of 162.2 µs for the single
fence and 146.7 µs per pass with loads. The two paths issue different
sizes of `rep stosq`. These measurements do not identify the cause of
the dense-case difference.

Selective clearing beat the full clear at every sweep size in both
phases. All three software TLBs won every loads-and-fence comparison
against selective shadow. At 2,048 tables the cold software medians
ranged from 32.26 to 33.09 µs per pass.

### Empty controls

Warm median **ns per iteration** over 64 iterations. These loops never
populate shadow tables. The clear-only control invokes the same clear
sequence as a fence and omits the CR3 reload and invalidation counter.

| Control | Selective | Full | TLB 64 | TLB 256 | TLB 1,024 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Countdown | 59.4 | 59.4 | 59.4 | 59.4 | 59.4 |
| Clear only | 60.9 | 878,348.4 | 96.9 | 101.6 | 192.2 |
| Complete fence | 173.4 | 895,996.9 | 96.9 | 103.1 | 195.3 |

## Refill cost and stable mappings

The three traversal workloads contain no timed fences. Cold traversals
start with empty mappings and make the number of passes in `reuse`.
Warm traversals retain those mappings and guest PTEs, then visit at least
65,536 pages, ending on a complete cycle. A single cold pass over 960
pages causes 960 shadow refills for reads and 1,920 for
first writes. Each first write follows a read and requires a permission
upgrade to set the guest dirty bit. The 960 contiguous virtual pages
occupy just two shadow leaf tables.

Median **ns per target access** for one cold pass over 960 pages. The
paired difference is selective minus full, computed within each round.

| Workload | Selective | Full | Median paired difference | Middle 50% of paired differences |
| --- | ---: | ---: | ---: | ---: |
| Sequential reads | 257.60 | 280.73 | −27.29 | −31.35 to −15.10 |
| Shuffled reads | 269.48 | 295.94 | −25.94 | −36.09 to −24.58 |
| First writes, load and store | 272.45 | 282.55 | −10.73 | −19.79 to −8.98 |

Among the 27 one-pass cases, selective won 25 and two were inconclusive.
This measures the net cost of refilling after each backend's own untimed
reset. Clearing 8 MiB before timing can change cache contents. The runs
cannot isolate the instruction cost of marking a bitmap bit.

Across the full grid of 189 traversal cases per phase, the comparison
between the two shadow variants was more mixed.

| Phase | Selective wins | Full wins | Inconclusive |
| --- | ---: | ---: | ---: |
| Cold | 117 | 3 | 69 |
| Warm | 4 | 22 | 163 |

The three cold losses were at 4,096 passes over 32 sequential pages, 65
shuffled pages and 32 first-write pages. The largest warm slowdown among
the 22 losses was 6.7% on 32 sequential pages after four cold passes
(3.545 versus 3.322 ns per load). Neither shadow variant had any warm
traversal refills. The timed warm loops therefore never updated the
bitmap. These results count each sampled case equally.

Against the software TLBs, selective shadow won 535 of 567 warm traversal
comparisons, lost one and left 31 inconclusive. On a cold shuffled
512-page traversal the crossover occurred between 16 and 64 passes
against the two smaller TLBs and between 64 and 256 against TLB 1,024.

## Reproduction

Run `cargo run --release -- bench` from the repository root on x64 Windows
with WHP enabled. The [host metadata](host.json) records the Ryzen 7 4800H,
Windows build 26300.10251, Rust 1.100.1 and seed `0x4D495341`.
The [harness](../../src/bench.rs) creates one fresh partition per trial
with one virtual processor and 4 MiB of RV32 RAM.

- **Sampling.** The 199 [original cases](../v0.1.1/report.md) and 14 new
  cases each run all five variants in rotating order. Discard the first
  round, then measure 11 rounds. The 11,715 measured trials produce
  23,430 [sample rows](samples.csv). Pair variants by workload, pages,
  reuse, round and phase. Startup and translation are shared by the two
  rows for each trial.
- **Timing.** Cache the [guest loops](../../src/bench/workload.rs) before
  timing. A pilot touches the backing pages, then a guest fence resets
  mappings. The host restores data and clean PTEs. Data-free controls
  prime only the terminal block. Each measured phase times one synchronous
  WHP run through `EBREAK`, including dispatch and the return to Windows.
  No overhead is subtracted.
- **Checks.** Outside the timer the harness checks the exit, final PC,
  sums, data, guest PTEs, block budget, refills, local faults and fences.
  It also checks the final cleared entries and empty tracker in both new
  sweeps. Unexpected exits or mismatches abort the run.
- **Comparison.** The [statistics code](../../src/bench/stats.rs) uses
  linearly interpolated quartiles at `(n − 1) × p`. It subtracts each
  alternative's time from selective shadow time in the same round.
  A win requires disjoint interquartile ranges and the middle 50% of
  paired differences entirely beyond the empty-run noise floor in the
  same direction. The floor is the largest empty-return IQR among the
  five variants (200 ns cold and 150 ns warm), divided by the same count
  as the timing.

See `target/misa-bench/summary.csv` for per-phase quartiles and
`comparison.md` for crossover intervals and both sweeps after a new run.
`cargo run --release -- bench --quick` runs 30 cases in three measured
rounds as a smoke test. These synthetic loops characterize one host.
Application speedups depend on working sets, access order and fence frequency.
