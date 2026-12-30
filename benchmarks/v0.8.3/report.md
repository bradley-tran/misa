# Misa v0.8.3 — Checkpoint and restore Linux

[Raw samples](samples.csv) · [Quartiles and paired differences](summary.csv) · [Host and run parameters](host.json)

**Incremental capture took 2.28–5.15 ms across the 12 workload and
backend medians. Full copies took 51.02–78.77 ms.** Rebuilding a fresh
partition took 30.42–33.07 ms from incremental checkpoints and
50.35–53.35 ms from full copies. Incremental capture won 132/132 paired
comparisons and incremental restore won 129/132.

The smaller checkpoint needs the original kernel and disk, plus all
changes up to the restore point. [Interactive saves](../../README.md#save-and-resume-linux)
use one independent file so they can be copied or resumed on their own.

## In-memory capture and restore

Times are host milliseconds on a Ryzen 7 4800H with Windows build
26300.10251. Each cell shows the median of 11 rounds. Change is the
median of incremental minus full time within each pair, in milliseconds.
The [summary](summary.csv) gives timing quartiles in nanoseconds.

| Guest and backend | Checkpoint | Full capture | Incremental capture | Change | Full restore | Incremental restore | Change |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| RV32 Shadow | First prompt | 78.43 | 2.28 | -76.16 | 52.59 | 31.12 | -19.59 |
| RV32 Shadow | After write | 51.04 | 5.12 | -45.99 | 50.38 | 33.04 | -17.94 |
| RV32 TLB64 | First prompt | 78.34 | 2.29 | -75.95 | 53.35 | 33.07 | -20.67 |
| RV32 TLB64 | After write | 51.04 | 5.12 | -45.93 | 50.35 | 32.69 | -17.35 |
| RV32 TLB256 | First prompt | 78.77 | 2.30 | -76.50 | 51.35 | 31.72 | -20.50 |
| RV32 TLB256 | After write | 51.02 | 5.04 | -46.04 | 50.51 | 32.46 | -18.08 |
| RV32 TLB1024 | First prompt | 78.66 | 2.28 | -76.42 | 52.16 | 30.42 | -21.89 |
| RV32 TLB1024 | After write | 51.19 | 5.15 | -46.05 | 51.47 | 32.82 | -17.89 |
| ARM Shadow | First prompt | 78.67 | 2.59 | -76.08 | 50.69 | 30.54 | -19.64 |
| ARM Shadow | After write | 51.42 | 2.46 | -48.95 | 50.56 | 31.59 | -19.94 |
| ARM TLB256 | First prompt | 78.53 | 2.53 | -76.01 | 51.57 | 31.18 | -20.71 |
| ARM TLB256 | After write | 51.56 | 2.51 | -48.97 | 50.49 | 32.18 | -17.87 |

Both paths start a new WHP partition and write a new private disk.
Incremental restore at the second checkpoint first reconstructs the
prompt state and then applies the changes since the prompt. Both
paths install the original kernel and generated device tree during
partition setup. Full restore then replaces all 128 MiB of RAM.

## What changed

A full capture copies 131,072 KiB of RAM and 32,768 KiB of disk.
The incremental counts below were identical across backends and
rounds within each guest. Each page or disk block is 4 KiB.

| Guest | Checkpoint | VP pages | Host pages | Both | Host only | RAM KiB | Disk KiB | Retained MiB |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| RV32 | First prompt | 953 | 87 | 86 | 1 | 3,816 | 4 | 38.92 |
| RV32 | After write | 2,726 | 21 | 9 | 12 | 10,952 | 1,032 | 50.62 |
| ARM | First prompt | 1,068 | 75 | 74 | 1 | 4,276 | 4 | 39.21 |
| ARM | After write | 660 | 9 | 4 | 5 | 2,660 | 1,032 | 42.82 |

The [WHP bitmap](../../src/whp/dirty.rs) alone missed one page on each
boot and additional pages during the write workload. The host records
virtio read buffers, request status, used-ring entries and indices,
RV32 SBI input and changes to accessed bits during host Sv32 fetches.
The union counts each RAM page once per interval. Disk writes use a
separate bitmap. The measurements combine RAM and disk changes, so
they do not isolate the savings from either mechanism.

Retained bytes count the original kernel, the base disk and the RAM
and disk data needed for that restore. The second point includes both
deltas, including pages changed twice. A full checkpoint retains the
kernel and 160 MiB of RAM and disk. These payload totals exclude
machine metadata, run indices, the live VM and verification copies.
The device tree is regenerated. Restore byte counts include every
copy into RAM and disk, including setup and parent data.

## Tracking overhead

Enabling tracking and clearing the initial bitmap took
4.71–4.84 ms. Querying and resetting both trackers took
1.49–1.51 ms per checkpoint, included in capture. Median paired changes
in guest execution time ranged from −2.94 to +0.90 ms through the first
prompt and from −0.83 to +3.55 ms from that prompt through the write.
The middle half of the differences included zero in all 12 comparisons.
These intervals include the cost of recording host writes during
execution. They exclude initial tracking setup, capture, restore and
byte comparisons.

## Saving a file

Each full checkpoint was also written to a new file and loaded again.
Times below are medians in milliseconds. Save includes encoding, CRC32,
writing, flushing and publishing the file. Load includes reading, checking
the header, validating the state and verifying CRC32. The file was read
immediately after writing, so these are warm filesystem results. The
[format](../../src/linux/checkpoint/file.rs) stores the original kernel,
named machine fields, guest RAM and the complete private disk.

| Guest and backend | Prompt save | Prompt load | After write save | After write load |
| --- | ---: | ---: | ---: | ---: |
| RV32 Shadow | 190.41 | 74.95 | 176.73 | 75.47 |
| RV32 TLB64 | 183.09 | 74.27 | 174.88 | 75.39 |
| RV32 TLB256 | 202.73 | 75.10 | 173.86 | 75.32 |
| RV32 TLB1024 | 180.10 | 74.90 | 179.81 | 75.91 |
| ARM Shadow | 187.53 | 75.05 | 175.53 | 75.19 |
| ARM TLB256 | 198.55 | 74.88 | 175.04 | 76.09 |

Save starts with a captured checkpoint. Load ends before partition
creation. The file timings exclude the in-memory operations above.
Incremental checkpoints have no file representation.

## Replay checks and reproduction

The [runner](../../src/linux/checkpoint/measure.rs) rotates backend order
and alternates the order of full and incremental trials. One warm-up
round is checked and excluded. Each trial uses a fresh copy of the
32 MiB seed, the guest's default disk cache and no WHP counter sampling.

The first capture follows the validated shell prompt with the write
command queued. RV32 runs the shuffled 8 MiB memory loop. Both guests
write and sync 1 MiB. At the next prompt the reboot command is queued.
The source continues through reboot, readback, verification and clean
poweroff. Each checkpoint independently replays the remainder of that
session with empty translation caches and data mappings.

All 72 pairs including warm-ups passed. The 288 restores matched their
source immediately and at the remaining boundaries. Checks covered
CPU and device state, guest time, pending input, serial output and every
RAM and disk byte, including first-boot RAM just before reboot.
Translation counters and x64 mapping activity can change after restore.
All 144 full file round trips matched the captured state and payloads.

All 232 release tests including WHP passed, along with both Linux
smoke suites and the [cross-process shell tests](../../linux/checkpoint.ps1).
The two managed disks and three seed images retained their original hashes.
Guest counters in all 180 rows of the quick WHP comparisons matched the
[v0.8.1 samples](../v0.8.1/samples.csv). Several quick regression checks
ran concurrently. The full checkpoint measurements ran separately.

Use the [Linux images and disk seeds](../../README.md#measure-linux-checkpoints)
and run each command separately.

```powershell
cargo build --locked --release
.\target\release\misa.exe linux target/misa-linux/Image --bench --compare-checkpoint
.\target\release\misa.exe linux target/misa-linux/arm/Image --arch arm --bench --compare-checkpoint
```

The published CSVs combine the two output directories with an `arch`
column. Use `--quick` for three measured rounds and the same correctness checks.
