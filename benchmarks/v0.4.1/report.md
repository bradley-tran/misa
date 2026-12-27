# Misa v0.4.1 — Linux block reuse inside WHP

**Median time to the BusyBox prompt fell by 92.1–92.8% on all four
backends**, exceeding the 20% target on this Ryzen 7 4800H. The default
shadow backend reached the prompt in 582 ms, down from 7.38 seconds.
Reuse was faster in all 44 boot pairs.

[Raw samples](samples.csv) · [Quartiles and paired differences](summary.csv) ·
[Host and run parameters](host.json)

## Time to the prompt

Each column shows median wall time in milliseconds, with the middle 50%
of 11 measured rounds in parentheses. The paired change is the median of
reuse minus classic within each round. The percentage reduction compares
the two medians.

| Backend | Classic, ms | Reuse, ms | Median paired change, ms | Reduction |
| --- | ---: | ---: | ---: | ---: |
| Shadow | 7,377.2 (7,368.3–7,381.9) | 581.5 (579.1–586.7) | -6,793.8 | 92.1% |
| TLB 64 | 7,741.0 (7,733.1–7,752.6) | 557.8 (555.9–558.7) | -7,182.3 | 92.8% |
| TLB 256 | 7,736.6 (7,726.3–7,748.2) | 557.2 (555.4–560.5) | -7,177.3 | 92.8% |
| TLB 1,024 | 7,744.8 (7,739.5–7,750.0) | 566.1 (564.7–569.2) | -7,178.7 | 92.7% |

## Userspace and disk workloads

Median wall time in milliseconds, from classic to reuse. Reuse was
faster in all 132 pairs across these three phases.

| Backend | Memory, ms | Write and sync, ms | Read after reboot, ms |
| --- | ---: | ---: | ---: |
| Shadow | 62.41 → 31.12 | 1,273.52 → 75.92 | 534.14 → 20.24 |
| TLB 64 | 83.01 → 49.79 | 1,313.17 → 70.36 | 551.27 → 18.01 |
| TLB 256 | 82.54 → 50.14 | 1,313.44 → 70.58 | 550.63 → 18.08 |
| TLB 1,024 | 83.08 → 50.27 | 1,313.25 → 71.70 | 551.02 → 18.11 |

With reuse enabled, the software TLBs reached the prompt slightly sooner
than shadow on this host. Shadow retained the lowest median for the
shuffled memory loop. It needed 31,119 data refills during that phase,
while every software TLB needed more than 525,000. Those counts were
unchanged by block reuse.

## What changed during boot

Every boot to the prompt executed **6,010,102 guest blocks**. The [runtime](../../src/runtime.rs)
could often recover a block locally after a first-level dispatch miss. Each
L2 hit required a successful instruction fetch and an exact match of the
saved instructions. The second-level hit rate is hits divided by probes,
so it excludes first-level hits.

| Boot counter | Shadow, classic | Shadow, reuse | Each software TLB, classic | Each software TLB, reuse |
| --- | ---: | ---: | ---: | ---: |
| New translations | 1,562,041 | 59,819 | 1,629,812 | 74,555 |
| WHP returns | 1,562,680 | 60,458 | 1,630,451 | 75,194 |
| Emitted x64 bytes | 260,299,855 | 10,747,198 | 432,488,570 | 22,229,139 |
| Code cache flushes | 248 | 1 | 412 | 3 |
| L2 probes | — | 1,474,643 | — | 1,476,462 |
| L2 hits | — | 1,414,758 | — | 1,401,841 |
| L2 hit rate | — | 95.94% | — | 94.95% |

The three software TLB sizes had identical counts in this table. Their
data refill counts differed. The classic and reuse variants of each
backend agreed on data refills, local page faults, invalidations, interrupts
and device activity. Each boot delivered 103 timer and 19 external
interrupts and completed 179 MMIO accesses.

The runtime rejected 44 shadow and 38 software TLB candidates per boot
because instruction fetch failed. The host handled these through the
normal fetch-fault path. No boot candidate failed the word comparison.
During the read phase after reboot, five candidates per backend had changed
words and went back through the translator.

Fewer code cache flushes also leave more first-level entries intact.
Consequently the number of avoided translations can exceed the number
of L2 hits. This experiment measures the combined effect of reuse and
greater code capacity. It cannot separate their contributions.

## Method and checks

The [runner](../../src/linux/measure.rs) uses the same release binary and
guest images for both configurations. The classic control uses the v0.4.0
dispatcher with 4,096 slots and 1 MiB of code. The default Linux
configuration adds 8 MiB of partition storage outside guest RAM. It uses
1 MiB for 65,536 L2 entries, 1 MiB for source words and 6 MiB for generated
code. Both start each boot with empty caches.

- One hart, 128 MiB of guest RAM and a private 32 MiB ext2 disk per trial.
  Each trial includes a guest reboot and a clean poweroff.
- One discarded warm-up round and 11 measured rounds. The four backends
  rotate through the starting position. Each backend runs the two variants
  consecutively and reverses their order in the next round.
- **Boot** starts immediately before first guest entry and ends at the
  first validated BusyBox prompt. Partition setup and disk copying occur
  outside the timed interval.
- **Memory** covers 256 shuffled passes over 2,048 pages (8 MiB). The
  [helper](../../linux/workload.c) checks the checksum `ba250d9a` afterward.
- **Write** covers creating a deterministic 1 MiB file, writing it in
  4 KiB chunks, syncing and closing it. **Read** opens the same file
  after reboot, reads it and closes it. The helper then verifies every
  word. Reboot clears the Linux page cache. Windows can still cache the
  backing file, so these are end-to-end guest timings.

The runner checks guest architectural state at the end of each measured
phase and compares counters over the same intervals. All 96 trials
passed, including the warm-up. Each of the 96 pairs of boot transcripts
was byte-identical across variants. The raw file contains 352 measured
samples, four per measured trial.

## Reproduce

Use the v0.4.0 guest artifacts or build them with `.\linux\build.ps1`.
From the repository root in PowerShell, run

```powershell
cargo run --locked --release -- linux target/misa-linux/Image --bench --compare-cache
```

Find the CSV files, host metadata and logs under
`target/misa-bench/linux/compare-cache/`. Add `--quick` for a separate
three-round check. CSV times are in nanoseconds. Quartiles use linear
interpolation at `(n - 1) * p`. The results apply to this host and workload.

| Artifact | SHA-256 |
| --- | --- |
| Linux 6.12.123 Image | `ae178bfcaa6b51eb70f953130040483fb6e040e766c61f7f2030157a447ea812` |
| Pristine rootfs.ext2 | `9051445576edffcb75ff728fc84915a3cef547609f4225f51212d8c2bb0a8bf1` |
