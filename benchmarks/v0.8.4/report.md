# Misa v0.8.4 — Retain multiple ARM shadow address spaces

[Raw samples](samples.csv) · [Quartiles and paired differences](summary.csv) · [Host and run parameters](host.json)

**Retaining roots with 2 MiB mappings reduced median ARM Linux RAM boot
and shell time by 7.20% and disk session time by 9.64%.** This policy
is now the ARM supervisor and Linux shadow default. With 4 KiB pages
alone the gains were under 0.5% on both workloads. The large-page policy
lost 6.94% on a probe that deliberately prevents promotion.

## Linux results and selection

The [reference host](host.json) ran Windows build 26300.10251 on a
Ryzen 7 4800H with Rust 1.100.1. Times are medians in milliseconds with
the middle 50% of 11 rounds. The single-root control uses the v0.8.3
invalidation policy in this build.

| Workload | Data mappings | Median, ms (Q1–Q3) | Paired change, ms | Reduction | Wins |
| --- | --- | ---: | ---: | ---: | ---: |
| RAM boot + shell | Single root | 557.29 (555.89–560.06) | — | — | — |
| | Retained 4 KiB | 555.59 (553.14–563.62) | +0.33 | 0.30% | 5/11 |
| | Retained 2 MiB | 517.18 (513.53–519.52) | −40.82 | 7.20% | 10/11 |
| | TLB256 | 652.28 (650.77–653.61) | +92.88 | −17.05% | 0/11 |
| Disk session | Single root | 1122.74 (1119.72–1133.57) | — | — | — |
| | Retained 4 KiB | 1117.19 (1115.07–1123.67) | −7.54 | 0.49% | 8/11 |
| | Retained 2 MiB | 1014.55 (1011.91–1015.96) | −110.20 | 9.64% | 11/11 |
| | TLB256 | 1091.02 (1086.43–1093.44) | −38.31 | 2.83% | 11/11 |

A candidate needs at least 5% lower median time and at least nine wins
in one workload, with at most 2% higher median time in the other. Only
the 2 MiB policy qualified. If both qualify the lower geometric mean of
the two normalized medians wins, with 4 KiB preferred on a tie.
Correctness checks apply before any default change.

| Disk session | Local x64 faults | CR3 reloads | Data invalidations | Large mappings installed | Peak leaf tables |
| --- | ---: | ---: | ---: | ---: | ---: |
| Single root | 409,898 | 31,267 | 31,267 | 0 | 2,048 |
| Retained 4 KiB | 395,357 | 24,802 | 16,572 | 0 | 11 |
| Retained 2 MiB | 110,734 | 24,802 | 16,572 | 37,022 | 6 |

Both retained policies made 8,230 root switches per disk session.
The other 16,572 CR3 reloads followed global invalidations. Large
mappings saved a further 284,623 local x64 faults compared with the
4 KiB policy. All four configurations delivered the same 980 guest data
aborts and 194 prefetch aborts and made 67,939 WHP returns per session.
No measured Linux workload evicted a root or exhausted the pool.

## Controlled costs

Each [loop](../../src/arm/program/linux/measure/roots/probes.rs) primes
translations and mappings before timing. Values are median host
nanoseconds per operation, including loop work. Each timed batch ran
until its block budget expired with one WHP return and zero translations.

| Operation | Count per batch | Single root | Retained 4 KiB | Retained 2 MiB | TLB256 |
| --- | ---: | ---: | ---: | ---: | ---: |
| User SVC and return | 4,096 | 3162.84 | 2086.67 | 2145.73 | 1335.33 |
| Timer IRQ and return | 4,096 | 3051.54 | 2316.16 | 2310.91 | 1409.06 |
| TTBR switch | 8,192 | 1362.72 | 1035.42 | 1037.63 | 661.66 |
| Page load, contiguous sections | 32,768 | 360.45 | 386.03 | 19.07 | 53.58 |
| Page load, fragmented sections | 32,768 | 365.24 | 388.93 | 390.60 | 53.80 |

The SVC loop loads the same virtual address in User and SVC modes.
The IRQ loop includes the user work between 16-tick SP804 deadlines
and the handler's MMIO acknowledgement. The TTBR loop alternates two
tables mapping one address to different data. These costs cover guest
exception and address-space transitions. They exclude Linux scheduling.
The retained policies avoided all timed RAM refills on these three loops.
TLB256 was faster on each.

The traversal loads one word per 4 KiB page of an 8 MiB region and
invalidates the guest TLB before each of 16 passes. Contiguous sections
needed only four large mappings per pass, reducing 32,768 faults to 64.
Reversing the physical order of each pair forced all three shadow
policies to handle 32,768 faults. Both sparse policies lost all 11
fragmented trials to the dense control.

## What changed

The [ARM runtime](../../src/runtime/arm.rs) still clears the untagged L1
dispatch table on exceptions, returns, mode changes and writes to CP15
translation registers. An L2 candidate still needs a fresh fetch check
and an exact byte match. The experiment changes data mappings only.

The [eight roots](../../src/arm_system/shadow.rs) distinguish the aligned
TTBR and User versus privileged access. Each has its own PML4, PDPT and
four low page directories. The upper direct mapping is shared. A switch
to a different root writes CR3 inside WHP with PCID disabled. An exception
between privileged modes can keep the active root. A root hit records
an existing tag, including a selection that needs no switch.

All eight roots share the original 8 MiB pool of 2,048 leaf tables.
Seven extra sets of upper tables use 168 KiB in previously unused
partition space. Tags, sparse tracking bitmaps and free indices also
fit below the code cache. Allocation size and guest RAM addresses stay
fixed. The peak column counts simultaneously linked 4 KiB leaf tables,
including the full 2,048 for the dense control. It is a high-water mark
since boot, with the larger peak reported for a two-boot session.

A miss fills an empty slot or recycles the least recently used one.
Eviction clears its mappings and returns zeroed leaf pages to the pool.
Pool exhaustion, writes to c1 or c3 and guest TLB maintenance discard all
roots' data mappings. The first refill or switch binds the next tag.
No mapping survives reboot or checkpoint restore.

The [large-page check](../../src/arm_system/mmu.rs) examines two adjacent
ARM section descriptors on the first refill of a 2 MiB region. Both must
be readable in the current mode, have the same effective write access,
and cover a contiguous, aligned 2 MiB span of RAM. The x64 entry is
non-executable. Incompatible sections use the regular 4 KiB path.
MMIO and nonuniform subpages still require individual checks.

## Method and reproduction

Build the [ARM Linux artifacts](../../README.md#boot-arm-linux) and run
the comparison separately from other benchmarks.

```powershell
cargo run --locked --release -- linux target/misa-linux/arm/Image --arch arm --bench --compare-shadow-roots
```

The [runner](../../src/arm/program/linux/measure/roots.rs) rotates the
four configurations by workload and round on the same host. It excludes
one checked warm-up and records 11 rounds. Add `--quick` for three rounds,
shorter controlled loops and no timing decision. The guest uses 128 MiB
of RAM with no WHP counter sampling. Each Linux RAM trial uses an 8 MiB
L2. Disk trials use fresh private copies of `benchmark.ext2` and a cold
32 MiB L2 on both boots.

RAM time sums boot and shell within each round, through the prompt after
the child and file checks. Disk time includes both boots, a synced 1 MiB
write, reboot, verified readback, shutdown and clean disk checks.
The individual phases overlap the aggregate measurements. Reduction
compares medians. The paired differences subtract the single-root
time within each round. A win requires a strictly shorter time.

For each workload the runner compares CPU registers, banked state, CP15,
devices, exceptions and virtual time across configurations. It checks
complete Linux serial output and final private disks. The excluded
warm-up also compares every RAM byte after each probe, before reboot
and at shutdown. Faults handled by the x64 page-fault handler and data
refills can differ. They are reported separately from guest aborts.

All 144 Linux boots and 240 controlled batches, including warm-ups,
passed these checks. A separate [stress suite](../../src/arm/program/tests/supervisor/roots.rs)
forced LRU eviction, exhausted the 2,048-page pool and exercised
revocation and remapping in inactive roots. All 243 release tests
including WHP passed, along with the RV32 and ARM Linux smoke suites
and the cross-process checkpoint checks. The two managed disks and
three seed images retained their original SHA-256 digests. The full
comparison ran separately from the quick regression checks.
