# Misa v0.6.3 — ARM Linux block reuse inside WHP

**The default shadow backend reached the BusyBox prompt in 458 ms,
down from 4.70 s.** Starting a child process and hashing a file took
56 ms, down from 1.14 s. Both shadow and TLB256 exceeded the 20% time
reduction target for each phase on this Ryzen 7 4800H. Reuse was faster
in all 44 measured phase comparisons.

[Raw samples](samples.csv) · [Quartiles and paired differences](summary.csv) ·
[Host and run parameters](host.json)

## Wall time

Times are in milliseconds. Each cell shows the median and middle 50% of
11 measured rounds. The paired change is the median of reuse minus classic
within each round. The reduction compares the two medians.

| Phase | Backend | Classic, ms | Reuse, ms | Paired change, ms | Reduction |
| --- | --- | ---: | ---: | ---: | ---: |
| Boot | Shadow | 4,700.87 (4,697.13–4,714.81) | 458.28 (457.27–464.61) | -4,238.06 | 90.25% |
| Boot | TLB256 | 4,903.91 (4,896.13–4,954.17) | 566.62 (563.49–567.40) | -4,342.41 | 88.45% |
| Shell | Shadow | 1,136.03 (1,134.74–1,138.65) | 56.41 (56.31–56.79) | -1,079.87 | 95.03% |
| Shell | TLB256 | 1,155.15 (1,154.06–1,161.58) | 57.39 (57.17–59.20) | -1,097.75 | 95.03% |

**Boot** starts just before the first guest entry and ends when the
[session driver](../../src/linux/session.rs) validates the first `misa#`
prompt on `ttyAMA0`. **Shell** covers the next two commands through the
prompt after `hash-ok`. The driver requires distinct shell and child PIDs
and the expected SHA-256 digest of `abc`.

```sh
echo shell=$$ && /bin/sh -c 'echo child=$$' && echo child-ok
printf abc >/tmp/misa-test && sha256sum /tmp/misa-test && echo hash-ok
```

The runner excludes partition setup and console mirroring. Timing includes
host translation, serial logging and response validation. Every session
continues through `sleep 1` and clean poweroff outside the measured phases.

## Translation work

Each row gives the counters for one phase. They were identical across
rounds for each configuration. WHP returns count exits to the Windows
application. Flushes count code or snapshot capacity evictions.

| Phase | Backend | Variant | Translations | WHP returns | Emitted bytes | Flushes |
| --- | --- | --- | ---: | ---: | ---: | ---: |
| Boot | Shadow | Classic | 937,773 | 937,892 | 212,884,743 | 203 |
| Boot | Shadow | Reuse | 50,750 | 50,869 | 11,055,531 | 1 |
| Boot | TLB256 | Classic | 955,926 | 956,045 | 398,679,960 | 380 |
| Boot | TLB256 | Reuse | 72,899 | 73,018 | 29,000,433 | 4 |
| Shell | Shadow | Classic | 232,146 | 232,166 | 47,173,805 | 45 |
| Shell | Shadow | Reuse | 4,638 | 4,658 | 1,005,891 | 0 |
| Shell | TLB256 | Classic | 231,952 | 231,972 | 85,552,267 | 82 |
| Shell | TLB256 | Reuse | 5,992 | 6,012 | 2,308,229 | 0 |

On an L1 miss the [partition runtime](../../src/runtime/arm.rs) checks
the virtual PC, instruction set, current fetch permissions and every
translated instruction byte. A hit restores L1 without leaving WHP.
The hit rate divides L2 hits by L2 probes, excluding L1 hits.

| Phase | Backend | L2 probes | Hits | Hit rate | Changed source | Denied fetch |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Boot | Shadow | 919,006 | 868,200 | 94.47% | 0 | 51 |
| Boot | TLB256 | 919,239 | 846,284 | 92.06% | 0 | 42 |
| Shell | Shadow | 230,701 | 226,047 | 97.98% | 0 | 14 |
| Shell | TLB256 | 230,701 | 224,693 | 97.40% | 0 | 14 |

Both variants use the same release binary, memory-backed guest registers
and 4,096 L1 slots. Classic uses the v0.6.2 dispatcher and 1 MiB code
cache. Reuse adds 8 MiB outside guest RAM for a 65,536-entry index,
1 MiB of snapshots and 6 MiB of x64 code. Fewer capacity evictions also
preserve more L1 entries. The timings measure the combined effect of
reuse and increased code capacity. This comparison cannot separate them.

## Checks and reproduction

The [runner](../../src/arm/program/linux/measure.rs) starts a fresh
128 MiB partition with empty caches for each trial. It rotates the backend
order, runs both configurations consecutively on each backend and
reverses their order every round. One warm-up round is discarded.

All 48 sessions passed, including warm-ups. Classic and reuse agreed on
registers, banked state, CP15, remaining budget, data refills, local page
faults and board state at both prompts and shutdown. All serial logs
matched the v0.6.2 smoke transcript byte for byte.

- Boot executed 5,344,455 blocks with 433 timer interrupts and 16,295 MMIO accesses.
- The shell commands executed 439,144 blocks with 45 timer interrupts,
  two UART interrupts and 1,790 MMIO accesses.
- `sleep 1` spanned 1,106,176 guest ticks and 111 timer interrupts.
  Every session powered off through `0x100001fc`.

Use the [v0.6.2 ARM image](../../README.md#boot-arm-linux) with SHA-256
`7415ab18d142d6e2ab7bf51cc8ab30f1c6cb92b66ddb95b2bed5631a1e296e15`.
From the repository root in PowerShell, run

```powershell
cargo run --locked --release -- linux target/misa-linux/arm/Image --arch arm --bench --compare-cache
```

Results and per-trial logs go to `target/misa-bench/linux/arm/compare-cache/`.
Add `--quick` for a separate three-round check under `quick/`. The raw
CSV has 88 measured samples in nanoseconds. Quartiles interpolate linearly
at `(n - 1) * p` in sorted order.
