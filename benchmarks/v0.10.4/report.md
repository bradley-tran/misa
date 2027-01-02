# Misa v0.10.4 — Reusing RV64 translations during NetBSD boot

**NetBSD reached its single-user prompt in 906–941 ms with reuse.**
On the Ryzen 7 4800H, the median fell 87.98–88.13% from the classic
dispatcher and 87.60–87.81% from the larger code cache alone. Reuse beat
both controls in every measured boot round on all four backends.

The release rule required at least 20% lower median boot time than
classic and a strictly lower median than large on each backend.
All four qualified. Disk-backed NetBSD now uses reuse by default at
a cost of 8 MiB of additional storage per partition.

[Medians](comparison.md) · [Raw samples](samples.csv) ·
[Quartiles and paired differences](summary.csv) · [Host and parameters](host.json)

## Time to the prompt

Host wall time in milliseconds. Parentheses show the middle 50% of
11 measurements. The last column pairs reuse and large within the same
round, then takes the median of those differences.

| Backend | Classic | Large | Reuse | Reuse minus large |
| --- | ---: | ---: | ---: | ---: |
| Shadow | 7,599.9 (7,584.2–7,652.5) | 7,431.8 (7,418.0–7,449.9) | 905.7 (902.1–931.2) | −6,534.9 |
| TLB64 | 7,827.0 (7,814.4–7,893.6) | 7,589.9 (7,583.2–7,619.0) | 941.0 (939.6–954.4) | −6,646.6 |
| TLB256 | 7,818.0 (7,790.2–7,823.6) | 7,575.8 (7,563.9–7,588.6) | 927.8 (925.4–945.0) | −6,645.3 |
| TLB1024 | 7,813.9 (7,806.9–7,860.2) | 7,577.7 (7,569.8–7,614.0) | 936.0 (933.6–974.3) | −6,634.4 |

Increasing code capacity alone saved 2.21–3.10% of median boot time.
On shadow it cut cache flushes from 515 to 83, but the host still
translated over 1.4 million blocks. With the same code capacity and
reuse enabled, only 66,498 translations remained.

## Where the work went

Every boot to the prompt executed 27,834,630 blocks, skipped 114,037 idle
ticks and read 1,462,272 disk bytes. The three software TLB sizes agreed
on the translation counters below. Each row was constant across rounds.

| Backend | Cache | Translations | Emitted x64 bytes | Cache flushes | WHP returns |
| --- | --- | ---: | ---: | ---: | ---: |
| Shadow | Classic | 1,454,910 | 539,751,868 | 515 | 1,474,096 |
| Shadow | Large | 1,417,938 | 525,624,572 | 83 | 1,437,124 |
| Shadow | Reuse | 66,498 | 27,595,475 | 4 | 85,684 |
| Each TLB | Classic | 1,469,546 | 745,545,542 | 711 | 1,488,732 |
| Each TLB | Large | 1,420,498 | 720,068,222 | 114 | 1,439,684 |
| Each TLB | Reuse | 72,365 | 41,207,546 | 6 | 91,551 |

| Boot with reuse | L2 probes | Hits | Hit rate | Denied fetches | Index replacements |
| --- | ---: | ---: | ---: | ---: | ---: |
| Shadow | 1,409,275 | 1,342,619 | 95.27% | 7 | 19,441 |
| Each TLB | 1,409,690 | 1,337,167 | 94.86% | 5 | 18,618 |

The [dispatcher](../../src/runtime.rs) probes L2 only on L1 misses.
The [RV64 fetch helper](../../src/runtime/rv64.rs) checks the current
translation and compares instruction bytes before restoring an L1
entry. Denied candidates took ordinary guest exceptions. No matching
candidate had changed bytes in either measured phase. The
[synthetic tests](../../src/rv64/tests/whp/reuse.rs) exercise that path.

Fewer translations also reduce capacity flushes, which clear both
levels. This preserves additional L1 hits, so the drop in translations
can exceed the number of L2 hits. All measured capacity flushes were
due to code space. In the CSV, `code_full` and `source_full` break down
`cache_flushes`. The separate `flushes` field counts virtio requests.

## Memory workload

The [shared loop](../../linux/memory.h) made 524,288 dependent updates
across 2,048 shuffled pages and returned checksum `ba250d9a` on every
boot. Times are medians in milliseconds. Each backend did the same data
refill work in all three configurations.

| Backend | Classic | Large | Reuse | Reduction from classic | Data refills |
| --- | ---: | ---: | ---: | ---: | ---: |
| Shadow | 53.34 | 52.66 | 31.92 | 40.16% | 12,855 |
| TLB64 | 83.15 | 82.30 | 59.85 | 28.03% | 532,535 |
| TLB256 | 83.18 | 82.18 | 60.40 | 27.39% | 526,382 |
| TLB1024 | 83.45 | 81.95 | 60.03 | 28.07% | 525,866 |

Each run executed 530,102 blocks during the loop and invalidated data
mappings 54 times. With reuse, shadow translated 22 blocks and returned
to WHP's caller 71 times. Each software TLB translated 23 and returned
72 times. Large required 4,314 translations and 4,363 returns on each
backend. Reuse won each of the 44 memory comparisons against large.

## Reproduction and checks

Use [x64 Windows with WHP](../../README.md#requirements). Docker Buildx
prepares the images and runs the functional QEMU reference.

```powershell
.\netbsd\build.ps1
.\netbsd\smoke.ps1 -CompareCache
cargo run --locked --release -- netbsd target/misa-netbsd/netbsd-GENERIC64 --disk target/misa-netbsd/rootfs.img --bench --compare-cache
```

The [runner](../../src/rv64/netbsd/measure.rs) used one release binary and
the [v0.10.3 kernel and disk](../v0.10.3/report.md#how-to-reproduce) for
all three configurations. Each trial starts with an empty cache, a fresh
partition, one hart, 128 MiB of RAM and a private 32 MiB disk.
Classic uses the original 1 MiB code region. Large and reuse both add
8 MiB at the same addresses, including 6 MiB for x64 code. Only reuse
uses the remaining space for a 1 MiB direct-mapped index and 1 MiB of
instruction snapshots. All configurations have 4,096 L1 slots.

The backend order rotates every round. Three consecutive trials for
each backend rotate the starting configuration. One checked warm-up
round was excluded. The 11 measured rounds yielded 132 boots and 264
samples. The smoke script uses three measured rounds for verification.
QEMU contributes no timings.

- **Boot** runs from first guest entry to the first validated shell
  prompt. Partition creation and disk copying precede this interval.
- **Memory** runs between the complete begin and end marker lines.
  Setup, checksum verification and shutdown are outside both intervals.
- **Checks** compare registers, CSRs, reservation, remaining budget,
  virtual time and devices at the timing boundaries and shutdown.
  The [session runner](../../src/rv64/netbsd.rs) compares the transcript,
  console queues, all RAM and the disk within each round. It also
  requires equal paging work between configurations on a given backend.
  All 144 transcripts matched byte for byte, including warm-ups.
- **Statistics** use nanoseconds and interpolated quartiles at
  `(n − 1) × p`. Differences subtract control from candidate within
  a round. Negative differences count as wins. Percentage reductions
  compare medians. These measurements describe one host and workload.
