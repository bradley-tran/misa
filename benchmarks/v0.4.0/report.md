# Misa v0.4.0 ? Shadow paging and software TLBs under Linux

**Shadow paging reached the BusyBox prompt in 7.30 seconds** on this
Ryzen 7 4800H. The three software TLBs took 7.65?7.68 seconds. The largest
relative difference came from updating one word per page in a shuffled
8 MiB working set. Shadow paging took 62.1 ms, about 26% less time than
the fastest software TLB median.

[Raw samples](samples.csv) ? [Quartiles and paired differences](summary.csv) ?
[Host and run parameters](host.json)

## Results

Median host wall time in **milliseconds**, with the middle 50% of the
11 measured rounds in parentheses. Lower is faster.

| Phase | Shadow | TLB 64 | TLB 256 | TLB 1,024 |
| --- | ---: | ---: | ---: | ---: |
| Boot to prompt | 7,296.6 (7,292.6?7,326.8) | 7,683.1 (7,652.7?7,685.5) | 7,656.4 (7,644.2?7,677.0) | 7,654.4 (7,646.0?7,691.5) |
| Memory | 62.07 (61.97?62.38) | 83.93 (83.52?84.21) | 83.70 (83.40?84.11) | 83.83 (83.73?84.25) |
| Write and sync | 1,260.8 (1,258.3?1,264.2) | 1,300.0 (1,297.8?1,304.8) | 1,298.0 (1,295.4?1,299.0) | 1,298.4 (1,297.8?1,300.8) |
| Read after reboot | 529.0 (527.1?531.7) | 545.4 (544.8?546.5) | 545.3 (543.9?547.5) | 544.1 (543.6?545.3) |

Shadow was faster in every same-round comparison here. Against TLB 1,024
it saved a median **352.9 ms at boot**, 21.79 ms for memory, 38.75 ms for
writes and 15.74 ms for reads. The summary computes each paired difference
as shadow time minus the other time in that round. Negative values favor
shadow. Paired medians can differ from subtracting the two column medians.

## What the counters show

Successful data refills per phase were constant within each backend.
Each row also shows the number of executed guest blocks, which matched on
all four backends.

| Phase | Blocks | Shadow | TLB 64 | TLB 256 | TLB 1,024 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Boot | 6,010,102 | 260,894 | 333,814 | 275,202 | 265,949 |
| Memory | 534,982 | 31,119 | 536,450 | 528,241 | 525,937 |
| Write | 524,391 | 17,099 | 19,325 | 18,682 | 17,102 |
| Read | 270,279 | 7,174 | 7,766 | 7,201 | 7,174 |

The [memory loop](../../linux/workload.c) visits 2,048 pages in the same
shuffled order on every pass. Even the largest direct-mapped software TLB
has only 1,024 slots. For this traversal, every page shares its slot with
another page visited before the next pass returns to it. The software
backends each recorded more than 524,288 refills, the number of target
updates. The phase also includes the index array, guest interrupt handling
and the completion marker. All variants recorded 42 data invalidations,
14 timer interrupts and zero MMIO accesses during this phase.

The read phase shows why refill counts alone cannot predict elapsed time.
Shadow and TLB 1,024 both recorded 7,174 refills. Shadow generated 114,301
translated blocks and TLB 1,024 generated 115,572. The two paths also emit
different instructions on hits. At boot, shadow returned from WHP 1,562,680
times against 1,630,451 for each software TLB. Translation, cache eviction
and host exits all contribute to end-to-end time. This experiment does
not isolate their individual costs.

## Timing boundaries and checks

The [runner](../../src/linux/measure.rs) used one hart, 128 MiB RAM, a
fresh partition and a private copy of the 32 MiB ext2 seed per trial.
Each trial required a clean guest reboot, a second boot and a clean poweroff.
All 96 boots passed, including the discarded warm-up. The host recorded
176 samples across 44 measured trials.

- **Boot** starts immediately before the first guest entry and ends at
  the first validated prompt. It includes translation, kernel initialization,
  mounting the writable root and starting ash. Disk copying and partition
  setup happen before the clock starts.
- **Memory** starts after allocating, touching and shuffling the pages.
  It runs 256 passes with dependent reads and writes. The helper checks
  the resulting state outside the interval using checksum `ba250d9a`.
- **Write** starts with a prepared deterministic 1 MiB buffer and includes
  file creation, 256 writes of 4 KiB, `fsync` and close. Each sample had
  one virtio flush and 1,056,768 bytes of block writes including metadata.
- **Read** opens the file after reboot, reads it in 4 KiB pieces and closes
  it. Every sample transferred 1,052,672 bytes from virtio. The helper
  checks every word against the original sequence after the timed interval.

The host uses a monotonic clock and takes counter snapshots at the same
serial markers. The benchmark logs serial output with terminal mirroring
disabled. The times include emulation, Linux filesystem work, synchronous
device handling and marker delivery. Reboot clears the Linux page cache.
Windows can cache the backing file across the reboot, so these numbers
describe the complete guest operation and cannot establish physical
storage throughput. Results apply to this host, guest and access pattern.

## Reproduce

```powershell
.\linux\build.ps1
cargo run --locked --release -- linux target/misa-linux/Image --bench
```

The run uses one discarded warm-up round and 11 measured rounds. Backend
order rotates one place each round. Quartiles use linear interpolation
at `(n - 1) * p`. The CSV files use nanoseconds. Logs and generated
results are under `target/misa-bench/linux/`. Add `--quick` for a separate
three-round check.

| Artifact | SHA-256 |
| --- | --- |
| Linux 6.12.123 Image | `ae178bfcaa6b51eb70f953130040483fb6e040e766c61f7f2030157a447ea812` |
| Pristine rootfs.ext2 | `9051445576edffcb75ff728fc84915a3cef547609f4225f51212d8c2bb0a8bf1` |
