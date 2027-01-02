# Misa v0.10.3 — Shuffled memory updates under NetBSD

**Shadow paging completed 524,288 page updates in a median 52.90 ms**
on this Ryzen 7 4800H. That took 36.1% less time than TLB256, the
fastest software TLB at 82.83 ms. Shadow finished the loop first in
all 11 rounds. Its advantage at boot was smaller, about 2.3% against
TLB256.

[All medians](comparison.md) · [Raw samples](samples.csv) ·
[Quartiles and paired differences](summary.csv) · [Host and parameters](host.json)

## Results

Host wall time in milliseconds. Each cell shows the median and the
middle 50% of the measurements. The last column pairs each memory
sample with shadow in the same round.

| Backend | Boot to prompt | Memory | Median extra memory time |
| --- | ---: | ---: | ---: |
| Shadow | 7,511.9 (7,492.9–7,527.5) | 52.90 (52.75–53.10) | — |
| TLB64 | 7,708.0 (7,694.9–7,724.7) | 83.22 (82.86–83.49) | 30.19 |
| TLB256 | 7,690.6 (7,682.3–7,700.8) | 82.83 (82.82–82.87) | 29.80 |
| TLB1024 | 7,693.2 (7,685.0–7,711.2) | 83.02 (82.81–83.30) | 30.18 |

Shadow reached the shell first in 10 of 11 rounds. Round 9 included
an 8.61 s TLB1024 boot and an 8.88 s shadow boot. Both passed the same
checks and remain in the results. Against TLB256 the median paired boot
advantage was 176.3 ms, with a middle 50% of 156.8–193.8 ms.

## What the memory loop measures

The probe touches one 32-bit word on each of 2,048 pages, then shuffles
the page indices once using seed `0x4d495341`. It visits the same order
256 times. Each update depends on the previous result and the value read
from that page. The 8 MiB describes the address range. Each pass updates
8 KiB of target words.

| Memory phase | Shadow | TLB64 | TLB256 | TLB1024 |
| --- | ---: | ---: | ---: | ---: |
| Successful data refills | 12,855 | 532,535 | 526,382 | 525,866 |
| Local x64 page faults | 12,894 | 0 | 0 | 0 |
| Translations | 4,424 | 4,601 | 4,601 | 4,601 |
| Generated x64 bytes | 1,937,714 | 2,785,756 | 2,785,756 | 2,785,756 |
| Code cache flushes | 1 | 3 | 3 | 3 |
| WHP returns | 4,473 | 4,650 | 4,650 | 4,650 |

The [software refill path](../../src/runtime/rv64.rs) indexes a single
slot with the low virtual page number bits. Even at 1,024 slots, each
page shares its slot with another page visited before the next pass.
Increasing capacity from 64 to 1,024 slots removed only 6,669 refills.
All three TLBs recorded more refills than the number of target updates.
The interval also includes index reads, interrupt handling and serial
output.

Each backend executed 530,102 blocks, invalidated data mappings 54 times
and took five timer and two external interrupts. No block I/O occurred
in the interval. Shadow incurred 54 CR3 reloads and used no fallback
accesses. The 39 extra local faults beyond its successful refills match
33 UART and six PLIC accesses. These local faults are handled inside WHP.

Boot executed 27,834,630 blocks and read 1,462,272 disk bytes. Shadow
required 1,454,910 translations and 515 code cache flushes. Each software
TLB required 1,469,546 translations and 711 flushes. Translation and
device handling contribute to the elapsed times alongside paging costs.

The two timed intervals exclude process launch, page setup and shutdown.
For example, the complete shadow session required 2,781,942 translations,
of which 1,322,608 fell outside both intervals. Adding the two medians
would omit substantial work.

## Comparison with RV32 Linux

The [v0.4.0 Linux run](../v0.4.0/report.md) also favored shadow on
this traversal. Its median was 62.07 ms against 83.70 ms for TLB256.
Shadow recorded 31,119 refills under Linux, compared with 12,855 here.
The two experiments share an access pattern and checksum but differ
in guest ISA width, compiled code, kernel, interrupt behavior and Misa
version. They support the same backend choice for this workload.
Absolute differences cannot be attributed to the OS alone.

## How to reproduce

Use x64 Windows with WHP enabled and the Rust MSVC toolchain. The image
build and reference check use Docker Buildx, directly or through WSL2.

```powershell
.\netbsd\build.ps1 -Rebuild
.\netbsd\smoke.ps1 -Bench
cargo run --locked --release -- netbsd target/misa-netbsd/netbsd-GENERIC64 --disk target/misa-netbsd/rootfs.img --bench
```

The [probe](../../netbsd/workload.c) and RV32 Linux use the same
[C loop](../../linux/memory.h). The NetBSD build uses GCC 14.2.0 and
binutils 2.44 for a static LP64D executable. Two uncached builds of
the [rescue disk](../../netbsd/image.sh) produced identical images.
The earlier NetBSD disk lacks the probe.

| Input | SHA-256 |
| --- | --- |
| NetBSD 11.1 GENERIC64 ELF | `5eaf8e79972b830e740a4de1e22f09a3e8ccfa5d2a941edc5e9570dfe2319d9a` |
| 32 MiB GPT disk with 30 MiB FFS | `76f723849e071f59ff84109ad1080e51088e337f181561aedff8cc83416fc802` |

The [reference machine](../../netbsd/reference.py) boots the same kernel
and disk on QEMU 10.0.13 with OpenSBI 1.6. During development, some
real-time QEMU boots faulted in the NetBSD virtio driver during shutdown.
Both disk checks now use `-icount shift=3`. Four alternating pairs of
shell and memory boots then powered off successfully. QEMU checks guest
behavior only. All reported times come from Misa.

The [runner](../../src/rv64/netbsd/measure.rs) starts each trial with one
hart, 128 MiB of RAM, a fresh WHP partition and a private disk copy.
The four backends rotate one position per round. Round zero is checked
and discarded. The full run retains 11 rounds, giving 44 trials with two
samples each. Add `--quick` for three rounds and 24 samples in a separate
directory. Results and per-boot logs go under `target/misa-bench/netbsd/`.

- **Boot** starts just before the first guest entry and stops at the
  first validated `# ` prompt. It includes mounting FFS on `dk0`,
  accepting the default single-user shell and receiving its prompt.
  Partition creation and disk copying occur before the clock starts.
- **Memory** starts when the host receives the complete
  `MISA memory begin` line and stops at the end of `MISA memory end`.
  Page initialization, shuffling and checksum verification fall outside
  this interval. Times include guest interrupt handling and delivery of
  the end marker. The host buffers the transcript without terminal output.
- **Validation** requires the checksum `ba250d9a`, a successful child exit,
  another prompt and clean poweroff. Each round compares the architectural
  state at the timing boundaries and the final registers, CSRs, virtual
  time, devices, console queues, serial bytes, all RAM and the whole disk.
  Translation and paging counters may differ by backend.

The host uses a monotonic clock. The CSV files store nanoseconds.
Quartiles interpolate at `(n - 1) × p`. Each paired difference subtracts
shadow time from the other backend's time in the same round. Negative
values favor the other backend. The `wins` column counts such rounds.
