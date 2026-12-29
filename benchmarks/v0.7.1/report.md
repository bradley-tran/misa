# Misa v0.7.1 — Faster ARM Linux disk sessions

**The four-way translation cache reduced median session time by 34.43%
on shadow and 47.40% on TLB256.** On this Ryzen 7 4800H, both backends
completed two cold boots, a synced 1 MiB write, file verification and
poweroff in about 1.1 seconds. The optimized configuration won all 22
paired session comparisons. It uses an additional 24 MiB per partition.

[Raw samples](samples.csv) · [Quartiles and paired differences](summary.csv) ·
[Host and run parameters](host.json)

## Wall time

Times are in milliseconds. Each cell shows the median and middle 50% of
11 rounds. Paired change is the median of optimized minus baseline within
each round. Reduction compares the two medians. Wins count rounds in which
the optimized configuration took less time.

| Phase | Backend | Baseline, ms | Optimized, ms | Paired change, ms | Reduction | Wins |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Whole session | Shadow | 1698.54 (1671.54–1725.10) | 1113.77 (1089.54–1124.19) | -588.55 | 34.43% | 11/11 |
| Whole session | TLB256 | 2042.70 (2023.06–2053.97) | 1074.43 (1059.09–1079.55) | -964.30 | 47.40% | 11/11 |
| First boot | Shadow | 621.55 (617.02–635.74) | 406.38 (401.69–411.20) | -214.24 | 34.62% | 11/11 |
| First boot | TLB256 | 708.84 (706.07–713.83) | 406.48 (405.32–410.42) | -300.11 | 42.65% | 11/11 |
| Write and sync | Shadow | 62.60 (62.19–64.66) | 51.81 (51.43–55.74) | -10.99 | 17.23% | 11/11 |
| Write and sync | TLB256 | 63.87 (63.81–63.97) | 48.63 (48.28–49.12) | -15.60 | 23.86% | 11/11 |
| Second boot | Shadow | 617.49 (610.39–641.70) | 407.44 (402.09–414.42) | -217.36 | 34.02% | 11/11 |
| Second boot | TLB256 | 706.39 (701.13–711.08) | 408.55 (402.77–414.52) | -295.79 | 42.16% | 11/11 |
| Read | Shadow | 29.72 (29.63–30.21) | 21.44 (21.05–21.66) | -8.42 | 27.86% | 11/11 |
| Read | TLB256 | 27.53 (27.31–27.76) | 18.98 (18.55–19.24) | -8.40 | 31.04% | 11/11 |

Boot accounted for most of the time saved. On shadow the median first
boot dropped by 215 ms and the second by 210 ms. The write and read
medians fell by about 11 ms and 8 ms. The session timer also covers work
between phases, including file preparation, verification and shutdown.

## Translation work

Both variants use the same v0.7.1 release binary, memory-backed guest
registers and 4,096 L1 slots. The baseline reproduces the v0.7.0 cache.
Its direct-mapped index uses 1 MiB with 1 MiB of instruction snapshots
and 6 MiB of x64 code. The optimized [cache](../../src/whp/cache.rs)
uses a 4 MiB index with four entries per set, 4 MiB of snapshots and
24 MiB of x64 code. Both use 65,536 sets.

These counters cover both boots and were constant across measured rounds
for each configuration.

| Backend | Variant | Translations | WHP returns | Emitted bytes | Index replacements | Cache flushes |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Shadow | baseline | 182,688 | 183,335 | 38,239,707 | 82,075 | 5 |
| Shadow | optimized | 67,292 | 67,939 | 13,482,304 | 8 | 0 |
| TLB256 | baseline | 258,410 | 259,057 | 100,063,421 | 76,453 | 15 |
| TLB256 | optimized | 67,292 | 67,939 | 24,704,564 | 8 | 0 |

The baseline filled its code arena five times on shadow and 15 times on
TLB256. Each flush discarded both dispatch levels. The larger arenas
lasted through each boot and the four-way index replaced only eight
entries per session. The L2 hit rate on L1 misses rose from 94.82% on
shadow and 92.68% on TLB256 to 98.09% on both. This comparison measures
the combined effect of associativity and capacity.

In the samples, `code_flushes` counts cache resets. `code_full` and
`source_full` identify which arena caused them, with simultaneous
overflow counted under code. `flushes` counts virtio disk flushes.

## Correctness

All 48 sessions passed, including warm-ups. Each pair agreed on registers,
banked state, CP15, remaining budget, refills, faults, virtual time,
board state and virtio device state at both prompts, the start and end
of each file operation, reboot and poweroff. All 48 first-boot serial
logs matched byte for byte. The 48 second-boot logs also matched.

Each measured session executed 15,601,072 guest blocks, delivered 1,728
timer interrupts and 85 block interrupts, and made 335 virtio register
accesses. All 96 boots shut down or rebooted with a clean ext2 filesystem,
zero I/O errors and no undefined instructions. Both managed disks and
both ARM seeds retained their SHA-256 digests.

## Timing boundaries

Each trial uses a private copy of the 32 MiB benchmark seed and a single
exclusive file handle across reboot. The [runner](../../src/arm/program/linux.rs)
creates a fresh WHP partition with 128 MiB of guest RAM, a new CPU, empty
translation caches and reset devices for each boot.

- **Whole session** starts immediately before first partition creation
  and ends after poweroff, the host file flush and clean ext2 check.
  It includes partition setup, both boots, the reboot, guest file
  verification and shutdown. Seed copying happens before timing starts.
- **First and second boots** each run from first guest entry to the
  validated `misa#` prompt on `ttyAMA0` with a writable ext2 root.
- **Write and sync** covers opening `/misa-io`, writing 256 pieces of
  4 KiB, `fsync` and close. Every write interval included one virtio
  flush and 1,056,768 bytes written including metadata.
- **Read** covers open, 256 reads of 4 KiB and close after reboot. Each
  interval transferred 1,052,672 bytes from virtio. The [helper](../../linux/workload.c)
  then checked every word against the original sequence before poweroff.

The phase clocks include serial marker delivery. Console mirroring is
disabled. Reboot clears the guest page cache. Windows may cache the disk
file, so these timings describe the complete emulated workload on this host.

## Reproduction

Run from the repository root on x64 Windows with WHP active.

```powershell
.\linux\build.ps1 -Arch arm
cargo run --locked --release -- linux target/misa-linux/arm/Image --arch arm --bench
```

The kernel SHA-256 was
`2552c08ab19de0a33712fa9e10d8f717f30b1e3b28c59a3478a4c8bc7df53d73`.
The separate `benchmark.ext2` SHA-256 was
`b12481a9823741857ea3fc0b94fe9d030ed213588f1032494ebc2bece98e9469`.
Two ARM rebuilds reproduced all ten artifact digests.

The [benchmark](../../src/arm/program/linux/measure.rs) alternates backend
order and reverses the variants within each backend every round. It discards
one warm-up round. The 44 measured sessions contribute five samples each
in nanoseconds. Quartiles use linear interpolation at `(n - 1) × p`.
The full run requires a median session time reduction of at least 20%
on each backend. Add `--quick` for three measured rounds without that
threshold. Find results and per-boot logs in `target/misa-bench/linux/arm/disk/`
or its `quick/` subdirectory.
