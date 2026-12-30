# Misa v0.8.1 — WHP execution costs

[Raw samples](samples.csv) · [Quartiles and counter medians](summary.csv) · [Host capabilities](host.json)

**ARM disk boots repeated 30,848 translations after every reboot.**
Each boot reached the prompt in about 400 ms and returned to Windows
31,066 times. Across a whole session, translation requests accounted for
67,292 of 67,939 returns (99.05%) on both backends. The second boot alone
spent a median 47.31 ms on shadow and 47.90 ms on TLB256 in WHP I/O
intercepts. The translator uses x64 port I/O to request work from Windows.

This makes the second boot a useful target for [v0.8.2](../../ROADMAP.md#v082--reuse-translations-across-guest-reboots-complete).
Equal counts cannot establish how many blocks are still valid. Measure
validated hits, rejected blocks, translation requests and prompt time
after recreating the partition. The intercept times include other host
requests and cannot predict the savings from retaining code.

## Where execution time went

All entries below are medians in milliseconds over 11 rounds. Wall time
includes both measurement boundaries. VP and intercept times come from
the sampled trials. The columns overlap, so adding them or subtracting
their sum from wall time would misstate host costs.

- ARM RAM on TLB256 had the most time in I/O intercepts for a single
  boot (114.56 ms). Shadow issued 20,427 fewer translation requests
  and spent 82.99 ms in I/O intercepts.
- The RV32 memory sweep on shadow spent 30.60 ms of a 31.87 ms sampled
  interval running the VP. It took 31,119 local x64 faults, with no
  guest page faults and a median of zero nested fault intercepts.
  TLB256 needed 528,241 refills and took 51.30 ms.
- The two-boot ARM disk session had the largest absolute hypervisor
  time, 122.75 ms on shadow and 128.75 ms on TLB256. It includes both
  boot rows and the intervening guest work.

| Workload | Phase | Backend | Wall off | Wall on | VP total | Hypervisor | I/O intercepts | Nested fault intercepts |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| RV32 disk | boot | Shadow | 579.76 | 581.97 | 377.71 | 97.82 | 91.30 | 5.95 |
| RV32 disk | boot | TLB64 | 560.01 | 559.81 | 305.10 | 119.74 | 113.71 | 5.74 |
| RV32 disk | boot | TLB256 | 561.85 | 560.11 | 305.09 | 120.03 | 113.89 | 5.72 |
| RV32 disk | boot | TLB1024 | 568.51 | 567.94 | 312.63 | 120.26 | 114.12 | 5.75 |
| RV32 disk | memory | Shadow | 31.84 | 31.87 | 30.60 | 0.50 | 0.47 | 0.00 |
| RV32 disk | memory | TLB64 | 51.18 | 51.56 | 50.64 | 0.36 | 0.30 | 0.00 |
| RV32 disk | memory | TLB256 | 51.69 | 51.30 | 50.30 | 0.36 | 0.30 | 0.00 |
| RV32 disk | memory | TLB1024 | 51.65 | 51.62 | 50.60 | 0.36 | 0.30 | 0.00 |
| RV32 disk | write | Shadow | 75.97 | 75.85 | 42.08 | 13.93 | 13.36 | 0.49 |
| RV32 disk | write | TLB64 | 70.70 | 70.19 | 35.92 | 13.87 | 13.34 | 0.50 |
| RV32 disk | write | TLB256 | 70.54 | 70.41 | 35.86 | 13.91 | 13.37 | 0.50 |
| RV32 disk | write | TLB1024 | 71.12 | 70.73 | 36.13 | 13.89 | 13.33 | 0.50 |
| RV32 disk | read | Shadow | 20.03 | 20.56 | 14.28 | 2.46 | 1.98 | 0.47 |
| RV32 disk | read | TLB64 | 18.27 | 18.37 | 11.78 | 2.57 | 2.08 | 0.48 |
| RV32 disk | read | TLB256 | 18.09 | 18.18 | 11.61 | 2.56 | 2.07 | 0.48 |
| RV32 disk | read | TLB1024 | 18.48 | 18.27 | 11.77 | 2.56 | 2.07 | 0.48 |
| ARM RAM | boot | Shadow | 482.53 | 490.09 | 285.65 | 89.21 | 82.99 | 5.88 |
| ARM RAM | boot | TLB256 | 579.52 | 585.24 | 310.78 | 120.57 | 114.56 | 5.64 |
| ARM RAM | shell | Shadow | 56.82 | 57.35 | 41.76 | 7.20 | 7.14 | 0.03 |
| ARM RAM | shell | TLB256 | 57.77 | 58.13 | 37.43 | 9.50 | 9.44 | 0.02 |
| ARM disk | boot | Shadow | 399.44 | 398.14 | 262.44 | 55.25 | 47.37 | 7.44 |
| ARM disk | boot | TLB256 | 403.44 | 402.18 | 252.59 | 57.61 | 47.54 | 9.65 |
| ARM disk | write | Shadow | 51.42 | 50.86 | 38.14 | 2.66 | 1.79 | 0.80 |
| ARM disk | write | TLB256 | 48.22 | 48.26 | 34.10 | 2.86 | 1.80 | 1.01 |
| ARM disk | boot 2 | Shadow | 394.65 | 395.58 | 259.74 | 55.28 | 47.31 | 7.42 |
| ARM disk | boot 2 | TLB256 | 399.85 | 404.65 | 254.44 | 58.02 | 47.90 | 9.67 |
| ARM disk | read | Shadow | 21.01 | 21.16 | 18.19 | 0.71 | 0.19 | 0.49 |
| ARM disk | read | TLB256 | 18.65 | 18.64 | 15.47 | 0.75 | 0.19 | 0.53 |
| ARM disk | session | Shadow | 1,078.30 | 1,076.09 | 742.09 | 122.75 | 103.92 | 17.71 |
| ARM disk | session | TLB256 | 1,057.41 | 1,058.57 | 693.84 | 128.75 | 104.80 | 22.75 |

## Cost of sampling

The median cost of reading all three sets at both ends of a phase
ranged from **4.9 to 7.9 µs**. An ARM disk session used ten snapshots,
including the two final readings before partition destruction. The
median total was **37.7 µs on shadow and 36.6 µs on TLB256**.

In 28 of 30 phase and backend combinations, the middle half of the
paired wall-time differences included zero. In the other two, the
sampled RV32 shadow read took longer in nine rounds, and the sampled
RV32 TLB256 memory sweep took less time in nine. These shifts exceed
the direct query time and point in opposite directions. The results
do not establish a consistent wall-time penalty or speedup. Sampling
remains opt-in.

Selected rows show quartiles of the same-round difference in inclusive
wall time (on minus off). The last column takes the median of
`100 × (on − off) / off` across pairs. Query time measures the reads
directly. The [summary](summary.csv) covers all 30 combinations.

| Workload | Phase | Backend | Queries, µs | Q1, ms | Median, ms | Q3, ms | Median paired change |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: |
| RV32 disk | memory | TLB256 | 7.3 | -2.04 | -0.91 | -0.04 | -1.76% |
| RV32 disk | read | Shadow | 7.2 | 0.14 | 0.25 | 0.52 | +1.24% |
| ARM RAM | boot | Shadow | 7.9 | -3.18 | 5.87 | 9.78 | +1.23% |
| ARM RAM | boot | TLB256 | 7.2 | -0.02 | 3.22 | 6.14 | +0.56% |
| ARM RAM | shell | Shadow | 4.9 | -0.09 | 0.40 | 0.86 | +0.71% |
| ARM RAM | shell | TLB256 | 5.1 | -0.05 | 0.38 | 0.75 | +0.67% |
| ARM disk | session | Shadow | 37.7 | -6.25 | -3.57 | 3.05 | -0.33% |
| ARM disk | session | TLB256 | 36.6 | -11.51 | -1.47 | 12.94 | -0.14% |

## What the counters count

The [sampler](../../src/whp/counters.rs) takes the difference between two
[VP counter readings](https://learn.microsoft.com/en-us/virtualization/api/hypervisor-platform/funcs/whvgetvirtualprocessorcounters)
while VP 0 is stopped. It converts 100 ns ticks to nanoseconds after
subtraction. An unavailable field, a failed query or a decreasing value
produces `NA` with a diagnostic in `counter_status`. An unavailable value
in any measured round also makes that field's median unavailable.

The [controlled test](../../src/machine.rs) runs two short RV32 programs.
[`sum`](../../src/demo.rs) reads and then writes a mapped page.
`protect` reads through a read-only alias, then attempts a store. The
guest handler sees cause 15 at PC `0x100c`. The word stays unchanged.

| Program | Backend | Refills | Local x64 faults | Guest page faults | WHP page-fault events | WHP page-fault intercepts | Nested fault intercepts | I/O intercepts | WHP returns |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| sum | Shadow | 2 | 2 | 0 | 0 | 0 | 19 | 3 | 4 |
| sum | TLB256 | 2 | 0 | 0 | 0 | 0 | 15 | 3 | 4 |
| protect | Shadow | 1 | 2 | 1 | 0 | 0 | 20 | 2 | 3 |
| protect | TLB256 | 1 | 0 | 1 | 0 | 0 | 16 | 2 | 3 |

These are observations on this host. The [x64 fault handler](../../src/runtime.rs)
runs inside the partition with exception exits disabled. A local fault
can install a mapping, route MMIO or lead to a guest trap. A successful
software TLB refill needs no local x64 fault. Guest counters advance at
[RV32 trap delivery](../../src/guest.rs) or [ARM abort entry](../../src/arm_system.rs).
Speculative translation checks leave them alone.

WHP reports events and intercepts independently. The zero values above
came from successful reads. Nested faults also appeared on TLB256.
`whp_returns` counts calls to `WHvRunVirtualProcessor` that returned to
Windows. Even in these small controls the I/O intercept count was one
below that count. The measurements do not identify the cause of that
difference.

## Work performed

The software counters below were constant within each phase and backend
across all 22 measured trials. The final column gives the median WHP
nested page-fault intercept count for the 11 sampled trials. RV32 boot
delivered 66 instruction, 34 load and 114 store page faults. Each ARM
disk boot delivered 59 prefetch and 141 data aborts before the prompt.

All 330 sampled phase rows had complete readings. WHP returned zero for
ordinary page-fault events and page-fault intercepts throughout. I/O
intercepts equaled the number of WHP returns during memory, shell, write
and read phases. Each boot had one fewer I/O intercept than returns
and one `OtherIntercepts` event. The two-boot session had two such events.
These relationships describe this run and are not validation rules.

| Workload | Phase | Backend | Translations | Returns | Refills | Local #PF | Guest faults | Nested intercepts |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| RV32 disk | boot | Shadow | 59,819 | 60,458 | 260,894 | 261,220 | 214 | 3,376 |
| RV32 disk | boot | TLB64 | 74,555 | 75,194 | 333,814 | 0 | 214 | 3,281 |
| RV32 disk | boot | TLB256 | 74,555 | 75,194 | 275,202 | 0 | 214 | 3,281 |
| RV32 disk | boot | TLB1024 | 74,555 | 75,194 | 265,949 | 0 | 214 | 3,284 |
| RV32 disk | memory | Shadow | 260 | 298 | 31,119 | 31,119 | 0 | 0 |
| RV32 disk | memory | TLB64 | 150 | 188 | 536,450 | 0 | 0 | 1 |
| RV32 disk | memory | TLB256 | 150 | 188 | 528,241 | 0 | 0 | 1 |
| RV32 disk | memory | TLB1024 | 150 | 188 | 525,937 | 0 | 0 | 1 |
| RV32 disk | write | Shadow | 8,679 | 8,750 | 17,099 | 17,134 | 0 | 266 |
| RV32 disk | write | TLB64 | 8,679 | 8,750 | 19,325 | 0 | 0 | 265 |
| RV32 disk | write | TLB256 | 8,679 | 8,750 | 18,682 | 0 | 0 | 265 |
| RV32 disk | write | TLB1024 | 8,679 | 8,750 | 17,102 | 0 | 0 | 265 |
| RV32 disk | read | Shadow | 1,186 | 1,290 | 7,174 | 7,258 | 0 | 259 |
| RV32 disk | read | TLB64 | 1,243 | 1,347 | 7,766 | 0 | 0 | 258 |
| RV32 disk | read | TLB256 | 1,243 | 1,347 | 7,201 | 0 | 0 | 258 |
| RV32 disk | read | TLB1024 | 1,243 | 1,347 | 7,174 | 0 | 0 | 258 |
| ARM RAM | boot | Shadow | 54,131 | 54,245 | 96,395 | 101,490 | 189 | 3,310 |
| ARM RAM | boot | TLB256 | 74,558 | 74,672 | 145,379 | 0 | 189 | 3,222 |
| ARM RAM | shell | Shadow | 4,569 | 4,589 | 28,470 | 26,729 | 62 | 12 |
| ARM RAM | shell | TLB256 | 6,025 | 6,045 | 30,414 | 0 | 62 | 10 |
| ARM disk | boot | Shadow | 30,848 | 31,066 | 118,316 | 123,091 | 200 | 4,160 |
| ARM disk | boot | TLB256 | 30,848 | 31,066 | 180,740 | 0 | 200 | 5,393 |
| ARM disk | write | Shadow | 1,132 | 1,154 | 286,405 | 24,473 | 0 | 326 |
| ARM disk | write | TLB256 | 1,132 | 1,154 | 290,182 | 0 | 0 | 373 |
| ARM disk | boot 2 | Shadow | 30,848 | 31,066 | 117,862 | 122,633 | 200 | 4,160 |
| ARM disk | boot 2 | TLB256 | 30,848 | 31,066 | 180,584 | 0 | 200 | 5,394 |
| ARM disk | read | Shadow | 65 | 105 | 274,053 | 12,404 | 0 | 261 |
| ARM disk | read | TLB256 | 65 | 105 | 275,476 | 0 | 0 | 262 |
| ARM disk | session | Shadow | 67,292 | 67,939 | 929,675 | 409,898 | 1,174 | 9,664 |
| ARM disk | session | TLB256 | 67,292 | 67,939 | 1,078,752 | 0 | 1,174 | 12,342 |

## Reproduction and checks

Run on x64 Windows with WHP enabled. Build the [Linux images](../../README.md#measure-whp-execution-costs)
and run these commands in order. The reference measurements used a Ryzen 7
4800H, Windows build 26300.10251 and Rust 1.100.1. The full comparisons ran
one at a time, after the builds and regression checks.

```powershell
cargo test --locked --release sampled_fault_controls -- --ignored --nocapture
cargo build --locked --release
.\target\release\misa.exe linux target/misa-linux/Image --bench --compare-whp-counters
.\target\release\misa.exe linux target/misa-linux/arm/Image --arch arm --bench --compare-whp-counters --ram-only
.\target\release\misa.exe linux target/misa-linux/arm/Image --arch arm --bench --compare-whp-counters
```

Each [comparison](../../src/linux/whp_bench.rs) rotates backend order,
alternates which member runs first and discards one warm-up round.
All guests use 128 MiB of RAM. RV32 disk and ARM RAM use 8 MiB of block
reuse storage. ARM disk uses the 32 MiB four-way cache. The two members
of each pair run the same executable with the same guest fault accounting.
The comparison measures the extra cost of querying WHP.

- [RV32 disk](../../src/linux/measure.rs) boots to the shell, updates
  2,048 shuffled pages, writes and syncs a 1 MiB file, reboots, then reads
  and verifies the file. Only the first boot to the prompt has a boot row.
- [ARM RAM](../../src/arm/program/linux/measure.rs) measures boot and the
  child-process and file-hash commands. Sleep and shutdown follow the
  timed shell interval.
- ARM disk measures both boots, a synced 1 MiB write and the read after
  reboot. The overlapping session row includes partition creation, file
  verification, reboot, poweroff, disk flushes and clean ext2 checks.
  Its VP values sum two whole-boot deltas, including execution between
  timed phases. Each new partition gets a fresh baseline.

For each trial, the runner retains logs under `target/misa-bench/whp/`.
The released CSVs combine those workload directories with a `workload`
column. `NA` also marks fields absent from a workload or disabled in a
control. The host file contains the three original metadata objects.

The run produced **88 measured pairs, 176 trials and 660 phase rows**.
Including warm-ups, all 336 boots had a passing status. Paired serial
logs and status files matched byte for byte. Guest checkpoints, virtual
time, device activity and deterministic counters matched within pairs.
All 72 disk pairs including warm-ups had identical final 32 MiB private
disk images. The runner compared the images after clean shutdown and
outside the session timer.

An independent check recomputed every summary from the raw rows and
compared the shared software counters with the default cache variants
in [v0.8.0](../v0.8.0/samples.csv). They matched. All 212 release tests
with WHP enabled, both Linux smoke suites, the standalone quick benchmarks
and the quick Linux comparisons passed.
