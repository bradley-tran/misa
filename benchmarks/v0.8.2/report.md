# Misa v0.8.2 — Reuse translations across ARM Linux reboots

[Raw samples](samples.csv) · [Quartiles and paired differences](summary.csv) · [Host and run parameters](host.json)

**Retaining the first boot's L2 cut median time to the second prompt by
36.24% on shadow and 37.04% on TLB256.** Both exceeded the 20% target.
Each warm boot reached the prompt with six new translations, down from
30,848. The whole session took about 14% less time. Peak L2 allocation
doubled to 64 MiB, and the read phase took longer on both backends.
Reuse across reboots remains a benchmark option.

## Wall time

The [reference host](host.json) ran Windows build 26300.10251 on a
Ryzen 7 4800H with Rust 1.100.1. Each time shows the median in milliseconds
and the middle 50% of 11 rounds. Paired change is the median of warm
minus cold within a round. Reduction compares the two medians. Wins
count rounds in which the warm trial took less time.

| Interval | Backend | Cold, ms | Warm, ms | Paired change, ms | Reduction | Wins |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Second boot | Shadow | 406.81 (404.90–408.89) | 259.40 (258.68–262.62) | -145.53 | 36.24% | 11/11 |
| Second boot | TLB256 | 406.17 (404.86–408.96) | 255.74 (254.55–258.60) | -149.82 | 37.04% | 11/11 |
| Reset to prompt | Shadow | 419.92 (418.46–421.74) | 272.56 (271.74–275.27) | -145.69 | 35.09% | 11/11 |
| Reset to prompt | TLB256 | 419.64 (418.51–423.37) | 268.57 (267.46–271.97) | -150.83 | 36.00% | 11/11 |
| Session | Shadow | 1112.79 (1110.94–1119.70) | 958.97 (955.72–961.75) | -153.13 | 13.82% | 11/11 |
| Session | TLB256 | 1068.44 (1067.33–1078.36) | 918.80 (915.44–926.42) | -149.88 | 14.01% | 11/11 |
| First boot | Shadow | 410.48 (408.74–414.04) | 408.77 (408.07–409.35) | -1.85 | 0.42% | 8/11 |
| First boot | TLB256 | 409.45 (406.24–412.02) | 410.76 (406.18–413.64) | 1.56 | -0.32% | 3/11 |
| Write and sync | Shadow | 54.05 (53.75–54.60) | 53.71 (53.14–54.01) | -0.50 | 0.64% | 7/11 |
| Write and sync | TLB256 | 48.91 (47.28–49.38) | 49.34 (48.96–49.64) | 0.20 | -0.88% | 3/11 |
| Read | Shadow | 21.97 (21.82–22.27) | 23.37 (23.11–23.60) | 1.61 | -6.38% | 1/11 |
| Read | TLB256 | 18.62 (18.61–18.93) | 20.52 (20.18–20.92) | 1.70 | -10.22% | 0/11 |

Including teardown and setup, the warm trial still reached the prompt
sooner in all 22 pairs. The median interval from reset request to the
next guest entry was 13.11 ms cold and 12.78 ms warm on shadow. On TLB256
it was 13.54 ms cold and 12.99 ms warm.

The warm read took longer in 21 of 22 pairs. Both variants executed
258,870 guest blocks and transferred 1,052,672 bytes. Reuse saved 40
translation requests during the read, but added 100,397 retained lookups
on top of 102,237 local probes. The comparison measures the combined
effect of these changes. It cannot isolate the cost of the extra lookup.

## What survives a reboot

The [v0.8.1 measurements](../v0.8.1/report.md) counted 30,848 translations
on each ARM disk boot. Equal counts left an open question. How many of the
first boot's translations would still pass the second boot's fetch checks?

The [runner](../../src/arm/program/linux.rs) gives both trials a fresh
32 MiB four-way L2 and an exclusive private copy of `benchmark.ext2`.
The guest writes and syncs 1 MiB, reboots, reads and verifies the file,
then powers off. Both boots have 128 MiB of RAM. Reboot recreates the
WHP partition, CPU, RAM, devices, L1 and data mappings. The disk handle
stays open.

The cold trial discards the old L2. The warm trial keeps its allocation
after partition destruction and [maps it](../../src/whp.rs) at the same
guest-physical addresses, outside ARM RAM. The index and snapshots are
read-only. The x64 code is readable and executable. The host publishes
new blocks only in a separate, empty L2 above the retained one. Both
caches disappear when the trial ends.

On each L1 miss the [runtime](../../src/runtime/arm.rs) walks the current
mapping once. It checks the local L2 first and tries the retained L2
if the local cache has no usable block. An exact virtual PC, instruction
set and byte match restores an L1 entry inside WHP. A denied fetch takes
one prefetch abort, even if both caches have a matching tag. Thumb calls
split across 1 KiB subpages stay in L1.

## Translation work and memory

Each backend recorded 1,098,558 L1 misses between second guest entry
and the prompt. On warm boots, none found a usable local entry. The
retained cache supplied 1,098,493 validated hits. These count repeated visits
to blocks, so the reduction in host translation requests is the better
measure of work avoided.

Of the remaining 65 probes, 59 matched a tag but failed the current
fetch check, one found different instruction bytes and five missed
the retained index. The guest took all 59 prefetch aborts on either
configuration. On cold boots only 51 of those aborts had a cached tag.
A rejected tag counts a cache lookup. The ARM abort count records what
the guest experienced.

| Interval | Cache | Translations | WHP returns | Emitted bytes on shadow | Emitted bytes on TLB256 |
| --- | --- | ---: | ---: | ---: | ---: |
| Second boot | Cold | 30,848 | 31,066 | 6,214,007 | 11,388,345 |
| Second boot | Warm | 6 | 224 | 1,385 | 2,947 |
| Session | Cold | 67,292 | 67,939 | 13,482,304 | 24,704,564 |
| Session | Warm | 34,210 | 34,857 | 6,856,786 | 12,562,843 |

The second boot avoided 30,842 translation requests and exactly as many
returns to Windows. Each variant still had 218 other returns before
the prompt. The session includes work between timed phases and the x64
entry, leave and trap stubs installed at each boot. Neither variant
exhausted a cache arena. The cold session had eight index replacements
and the warm session had four.

Peak allocated L2 storage rose from **32 to 64 MiB**. Each allocation
contains a 4 MiB index, 4 MiB for instruction snapshots and 24 MiB for
code. These are committed allocation sizes. The experiment did not
measure resident memory.

| Cache at checkpoint | Occupied entries | Snapshot bytes | Code bytes on shadow | Code bytes on TLB256 |
| --- | ---: | ---: | ---: | ---: |
| Retained at reboot | 34,084 | 586,424 | 6,841,445 | 12,535,006 |
| Fresh at second prompt, cold | 30,846 | 532,192 | 6,214,007 | 11,388,345 |
| Fresh at second prompt, warm | 6 | 80 | 1,385 | 2,947 |
| Fresh at poweroff, warm | 97 | 1,524 | 15,283 | 27,779 |

The `local_*` and retained storage columns describe occupancy at the
end of each interval. Snapshot and code byte counts include space used
by superseded entries since the last cache reset. The retained cache
stays fixed. Only a fraction of the extra arena filled during this
workload. A smaller local cache would need a separate comparison.

## Correctness and regressions

All 24 pairs including warm-ups matched at both prompts, the start and
end of each file operation, reboot and poweroff. The checks covered
registers and banks, CP15, remaining budget, virtual time, faults,
interrupts and device state. All 96 boots passed with a clean filesystem
and zero I/O errors. The serial logs and final 32 MiB private disks
matched byte for byte within each pair. Both managed disks and all three
disk seeds retained their SHA-256 digests.

The [reboot tests](../../src/arm/program/linux/tests/reboot.rs) checked
the original backing address and WHP access permissions. They covered
incompatible backends, runtime vectors, register bindings, RAM sizes
and cache layouts. Remaps, changed instructions, permission revocation,
split Thumb calls, collisions and local cache resets left the retained
bytes intact.

All 221 release tests including WHP passed, as did both Linux smoke
suites and all quick benchmarks. Across 180 rows from the three quick
WHP comparisons, every software counter matched the
[v0.8.1 samples](../v0.8.1/samples.csv). Some quick regression checks
ran concurrently. The full reboot comparison ran on its own and
supplied all timings above.

## Timing boundaries

The [benchmark](../../src/arm/program/linux/measure.rs) rotates backend
order, alternates which trial runs first and discards one warm-up round.
The full run uses 11 measured rounds. WHP counter sampling stays off.
`whp_returns` counts returns from `WHvRunVirtualProcessor` to Windows.

- `boot` and `boot2` run from guest entry to the validated `misa#` prompt
  with a writable ext2 root. The 20% target applies to `boot2` separately
  on each backend.
- `reboot_to_prompt` starts when the host observes the guest reset request
  and ends at the second prompt. It includes the first disk flush and
  superblock check, partition teardown, cache handoff and new machine
  setup. Its guest counter deltas are the same as `boot2`.
- `write` includes the 1 MiB write and sync. `read` covers the readback.
  The guest verifies the bytes after the read timer stops.
- `session` includes both boots, the intervening work, file verification,
  poweroff, host flush and clean ext2 check. Copying the seed and comparing
  the final disks happen outside this interval. The intervals overlap.

## Reproduction

Use x64 Windows with WHP enabled. Build the [ARM images](../../README.md#boot-arm-linux)
if the kernel or benchmark seed is missing. Run the comparison on its own.

```powershell
cargo build --locked --release
.\target\release\misa.exe linux target/misa-linux/arm/Image --arch arm --bench --compare-reboot-cache
```

Find the CSVs, host metadata and per-boot logs in
`target/misa-bench/linux/arm/compare-reboot-cache/`. Add `--quick` for
three measured rounds with the same correctness checks and no timing
requirement. These files go in the `quick/` subdirectory.
