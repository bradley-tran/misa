# Misa v0.8.0 — Shared RV32 machine checks

The [standalone supervisor](../../tests/fixtures/rv32-sbi.S) and diskless
RV32 Linux run on the same [SBI machine](../../src/rv32/system.rs). The
ELF needs no Linux image, disk or boot messages. The default RV32 and
ARM supervisor programs still returned 43 on every supported backend.

## Supervisor

```powershell
cargo run --locked --release -- run-s tests/fixtures/rv32-sbi.elf --machine rv32-sbi --backend all
```

All four backends printed `Sv32 active` followed by `Timer handled` and
requested a cold reboot at PC `0x4001010c`. Each executed 40 blocks with
36 translations and 42 WHP returns. The 10 MHz clock reached tick 1,035,
including 995 ticks skipped in `WFI`. The handler checked the trap cause,
saved PC and deadline, then disarmed the timer and returned with `SRET`.

The [WHP test](../../src/rv32/supervisor.rs) repeated the boot on shadow
and TLB256. It changed a RAM word outside the loaded image and queued
input before discarding the partition. The next boot started with zeroed
memory at that address, empty input and fresh CPU and cache state. All
four runs agreed on registers, RAM, console bytes, time, one delivered
timer interrupt and the reset request.

Both fixture rebuilds with Rust 1.100.1 produced SHA-256
`cac4aa3c35dc859794fad855f06bc824a54b6bf361fabc5542a0a42f777f2cdc`.
The [independent interpreter](../../src/reference.rs) also ran the fixture
with a single instruction per block.

## Linux regression checks

All 204 release tests passed with WHP enabled. The [smoke suites](../../linux/smoke.ps1)
passed 28 RV32 boots and 16 ARM boots. The twelve disk reboot pairs
verified twelve distinct file digests, loss of the temporary RAM file
and clean filesystem shutdown.

For each release the benchmarks exercised 64 RV32 disk boots, 16 ARM
RAM boots and 64 ARM disk boots, including warm-ups. All 144 pairs of
`status.txt` files matched byte for byte across versions. The 80 ARM
serial transcripts also matched exactly. The 64 RV32 transcripts matched
after replacing only the SBI implementation version (`0x702` to `0x800`).
The 240 measured phases per version had identical counters, including
block counts, idle ticks, interrupts, translations, WHP returns and I/O.

The benchmark harnesses compared guest state at phase boundaries between
cache variants within each version. Cross-version checks used the recorded
diagnostics, counters and transcripts. Disk verification used guest file
readback after reboot and clean ext2 checks. Each trial discarded its
private disk on close.

## Linux wall time

[Raw samples](samples.csv) · [All medians](summary.csv) · [Host and run parameters](host.json)

The table shows medians in milliseconds for the default cache layouts.
A positive change means v0.8.0 took longer. The summary includes the
classic RV32 and ARM RAM controls and the ARM disk baseline cache.

| Guest | Phase | Backend | v0.7.2, ms | v0.8.0, ms | Change |
| --- | --- | --- | ---: | ---: | ---: |
| RV32 disk | Boot | Shadow | 576.91 | 576.88 | <0.01% |
| RV32 disk | Boot | TLB64 | 561.65 | 549.60 | -2.15% |
| RV32 disk | Boot | TLB256 | 556.36 | 556.50 | +0.02% |
| RV32 disk | Boot | TLB1024 | 566.54 | 561.43 | -0.90% |
| ARM RAM | Boot | Shadow | 493.97 | 488.84 | -1.04% |
| ARM RAM | Boot | TLB256 | 596.04 | 584.94 | -1.86% |
| ARM RAM | Shell | Shadow | 58.34 | 57.36 | -1.67% |
| ARM RAM | Shell | TLB256 | 58.53 | 58.21 | -0.56% |
| ARM disk | Two-boot session | Shadow | 1164.03 | 1084.15 | -6.86% |
| ARM disk | Two-boot session | TLB256 | 1145.18 | 1057.87 | -7.62% |
| ARM disk | Repeat | Shadow | 1080.67 | 1095.61 | +1.38% |
| ARM disk | Repeat | TLB256 | 1037.89 | 1072.94 | +3.38% |

Median RV32 boot time changed by at most 2.15% with reuse. The largest
increase among RV32 phases was 1.38% for the shadow write and sync.

The first ARM disk comparison had a wide spread. For example, v0.7.2
TLB256 session times with the default cache ranged from 1,110 to 1,791 ms.
Repeating the disk comparison in reverse release order with no concurrent
builds changed the sign of both session differences. All recorded counters
and guest logs matched the first run. These timings do not establish a
consistent ARM disk speedup or slowdown. Cache defaults remain unchanged.

## Reproduction

Build v0.7.2 (commit `6ce8b44`) and v0.8.0 on the same host in
release mode with the same kernel and seed files. Save each run's
results before switching builds, since the benchmark commands reuse
their output paths.

```powershell
cargo test --locked --release -- --include-ignored
.\linux\smoke.ps1
.\linux\smoke.ps1 -Arch arm
cargo run --locked --release -- linux target/misa-linux/Image --bench --quick --compare-cache
cargo run --locked --release -- linux target/misa-linux/arm/Image --arch arm --bench --quick --compare-cache
cargo run --locked --release -- linux target/misa-linux/arm/Image --arch arm --bench --quick
```

Each quick comparison discards one warm-up round and measures three
rounds with 128 MiB of guest RAM. The cache variants alternate order
within each build. Run each command on v0.7.2 first, then on v0.8.0.
Repeat the last command on v0.8.0 followed by v0.7.2 for the
`arm-disk-repeat` rows.
The host was a Ryzen 7 4800H running Windows build 26300.10251 with
Rust 1.100.1. Other development work, including builds, took place during
the baseline run. Treat these short runs as regression checks. They
cannot isolate the effect of the refactor on host wall time.

The sample file combines the original CSVs with workload and version
columns. Blank fields indicate counters unavailable for that workload.
The summary compares the same workload, backend, cache variant and phase
across releases using `100 × (v0.8.0 median / v0.7.2 median − 1)`.
