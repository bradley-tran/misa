# Misa

Misa is an experimental CPU emulator built around dynamic binary
translation and Windows Hypervisor Platform (WHP). The long-term goal is to run
non-native operating systems on Windows.

Misa boots [RV32 Linux](#boot-linux) and [ARM Linux](#boot-arm-linux)
into persistent BusyBox shells with separate writable disks.
You can [save a running shell](#save-and-resume-linux) and resume it in
another process, including its open files, pending input and virtual clock.
It also runs freestanding RV32IMA, [RV64GC](#run-an-rv64-program) and
[ARMv5TE](#run-an-arm-program) programs.
ARM programs can mix ARM and Thumb functions and use ARMv5TE DSP arithmetic.
`misa run` and [`misa run-s`](#run-a-supervisor-program) detect the architecture
from the ELF header. Supervisor programs on [RV32](#supervisor-guest-contract),
[RV64](#rv64-supervisor-guest-contract) and [ARM](#arm-supervisor-guest-contract)
can manage page tables, run user code and handle exceptions.
A [standalone RV32 supervisor](#rv32-sbi-machine)
can also use the same SBI machine as Linux, including its console,
virtual timer and reset services.
The [RV64 SBI machine](#rv64-sbi-machine) boots [NetBSD/riscv64](#boot-netbsd)
into a single-user shell with a persistent FFS root. It also runs a supervisor
that switches to a high Sv39 address, writes to the debug console and
handles a timer interrupt before shutdown. Both ELFs boot on QEMU with OpenSBI.

Misa translates guest instructions to x64 and executes the generated code
alongside a Rust runtime at Ring 0 **inside a WHP partition**. It explores
whether the x64 MMU can accelerate RISC-V Sv32, Sv39 and ARMv5TE data accesses.

The [RV64 runner](src/rv64/program.rs) supports fixed Sv39 mappings and
[guest-managed Bare and Sv39 translation](#rv64-example).
The checksum and [Rust atomics example](tests/fixtures/rv64-atomics.rs)
run above 4 GiB on shadow paging and all three software TLB sizes.
The [compressed build](#run-an-rv64-program) of the atomics example mixes
16-bit and 32-bit instructions in 114 bytes of guest code.
The [floating-point example](tests/fixtures/rv64-float.rs) uses both
precisions and checks dynamic rounding and the inexact flag inside WHP.
Both canonical halves of the address space are available with 4 MiB of
physical memory by default or 128 MiB on the SBI machine.

With [translated block reuse](#measure-netbsd-block-reuse) inside WHP,
NetBSD reached the read-only benchmark prompt in 906–941 ms on the reference
host. The [v0.10.4 comparison](benchmarks/v0.10.4/report.md) measures
reuse against both the original dispatcher and a larger code cache.
The [v0.10.3 comparison](benchmarks/v0.10.3/report.md) introduced the
same [8 MiB memory loop](linux/memory.h) used on RV32 Linux.

The [Sv39 comparison](benchmarks/v0.9.5/report.md) measures sparse shadow
paging and three software TLBs. A [benchmark-only 2 MiB policy](#measure-sv39-paging)
reduced a cold traversal of 512 pages under a guest superpage from
512 shadow faults to one. Results varied with reuse and address spacing.

ARM supervisor and Linux guests now [retain shadow mappings](#arm-address-translation-and-maintenance)
across exceptions and address-space switches. With 2 MiB mappings for
compatible sections, the [v0.8.4 comparison](benchmarks/v0.8.4/report.md)
measured 7.20% less time for ARM RAM boot and shell work and 9.64% less
for the complete ARM disk session. [Run the comparison](#measure-arm-shadow-paging)
to check the tradeoffs on your host.

The [v0.8.3 comparison](benchmarks/v0.8.3/report.md) measures full copies
and incremental [Linux checkpoints](#measure-linux-checkpoints) on all six
guest and backend combinations. It reports the cost of tracking changes,
copying memory, rebuilding the machine and saving a file.

In the [v0.8.2 experiment](benchmarks/v0.8.2/report.md), ARM Linux
[reused translations after reboot](#measure-arm-linux-reboot-reuse) in a
fresh WHP partition. Median second-boot time fell 36.24% on shadow and
37.04% on TLB256. The experiment doubles peak L2 storage to 64 MiB.
The [v0.8.1 measurements](benchmarks/v0.8.1/report.md) compare WHP
runtime, intercepts and page faults across three Linux workloads.
[Run the comparison](#measure-whp-execution-costs) to measure the overhead
of sampling on your host.
The [v0.8.0 checks](benchmarks/v0.8.0/report.md) cover the shared RV32
machine and compare RV32 and ARM Linux workloads with v0.7.2.
The [v0.7.2 experiment](benchmarks/v0.7.2/report.md) tests whether the
registers used most often by one compiled ARM program also speed up
other programs. [Run the comparison](#profile-guided-arm-register-selection)
on ten traces and two Rust ELFs.
The [v0.7.1 measurements](benchmarks/v0.7.1/report.md) compare ARM disk
sessions with the original and four-way translation caches. The workload
writes and syncs a file, reboots, checks the file and powers off.
The [v0.6.3 measurements](benchmarks/v0.6.3/report.md) compare time to the
ARM Linux prompt and time to run shell commands with and without block reuse.
The [v0.4.1 measurements](benchmarks/v0.4.1/report.md) compare Linux
with and without translated block reuse on all four public backends.
The [v0.4.0 report](benchmarks/v0.4.0/report.md) compares shadow paging and
software TLBs during boot, userspace memory access and disk I/O.
The [v0.1.3 measurements](benchmarks/v0.1.3/report.md) compare selective
shadow clearing with the original 8 MiB clear and three software TLB sizes.
The [ARMv5TE experiment](#compare-armv5te-register-mappings) measures how
keeping guest registers in x64 registers affects translated loops.
See the [roadmap](ROADMAP.md) for completed milestones and the
[ARMv5TE guest plan](ROADMAP.md#armv5te-guest-support).

## Requirements

Use x64 Windows with Windows Hypervisor Platform enabled, an active hypervisor,
the Rust `x86_64-pc-windows-msvc` toolchain and MSVC build tools. Cargo builds
and embeds the runtime using `rustc` and the toolchain's `rust-lld`.

## Boot NetBSD

Build the disk from the repository root, then start a single-user shell
in a Windows console. The [build](netbsd/build.ps1) needs Docker Buildx
directly or in the default WSL2 distribution and network access on first use.
The v0.10.3 and v0.10.4 kernel and disk work unchanged.

```powershell
.\netbsd\build.ps1
cargo run --locked --release -- netbsd target/misa-netbsd/netbsd-GENERIC64 --shell
```

**Starting with v0.10.5, `--shell` saves changes.** For the previous
private, read-only session, add `--disposable` and press Enter at the
shell selection prompt.

The default shell automatically starts `/rescue/sh`, mounts tmpfs on
`/tmp` and remounts the FFS root writable. At the `#` prompt, save a file
and reboot.

```sh
echo hello >/greeting
echo temporary >/tmp/note
reboot -q
```

After reboot, `cat /greeting` prints `hello` and `ls /tmp/note` reports
that the file is gone. Use `halt -pq` to save and power off. Start the
same command with `--backend tlb256` to read the file in another process.
The shell runs as root with static [rescue tools](https://man.netbsd.org/rescue.8).
Expect warnings about entropy, the missing time-of-day clock and
`/etc/pwd.db`. The image omits multi-user startup and networking.

### NetBSD disk and recovery

On first launch Misa copies `rootfs.img` from beside the kernel into
`.misa/netbsd/rootfs.img` under the working directory. Use `--disk <seed.img>`
to override the seed. All four backends share the managed disk. An
existing image opens without the seed. Rebuilding the guest and running
`cargo clean` leave the managed disk in place.

Misa holds an exclusive session lock across reboots and runs the guest
on a private working copy. After a clean guest unmount and SBI reboot
or shutdown, it flushes the disk, checks both GPT copies and the
[FFS clean flag](https://github.com/NetBSD/src/blob/netbsd-11/sys/ufs/ffs/fs.h)
and replaces the saved image atomically. Each reboot starts a fresh WHP
partition with empty translation caches, reset devices and a new clock.

**Ctrl+] discards all changes since the last clean reboot or shutdown,
even after `sync`.** A failed boot or save also leaves the last saved
image intact. Keep space for a 32 MiB replacement beside the managed disk
and a 32 MiB working copy in the Windows temporary directory.

Misa refuses incompatible or unclean images. Stop Misa and back up
the entire image before attempting recovery. Use NetBSD `fsck_ffs` on
the unmounted `netbsd-root` partition of a copy. To start fresh, move
the managed image to a backup location and launch again with the seed present.

The [image builder](netbsd/image.sh) uses the stock NetBSD 11.1 GENERIC64
kernel and the [riscv64 rescue set](https://cdn.netbsd.org/pub/NetBSD/NetBSD-11.1/riscv-riscv64/binary/sets/).
It also builds a static [memory probe](netbsd/workload.c) using a pinned
RISC-V GCC and binutils inside Docker. The [startup code](netbsd/start.S)
uses the [NetBSD RISC-V system call convention](https://github.com/NetBSD/src/blob/netbsd-11/sys/arch/riscv/riscv/syscall.c)
for output and exit. The build checks both archive digests, the kernel,
the probe's ELF headers and the resulting disk.
Use `.\netbsd\build.ps1 -Rebuild` to recreate the disk without reusing
its build stage. The only GPT partition is a 30 MiB FFS filesystem.
The device tree passes `root=dk0 -s` to the kernel.

### Check the NetBSD shell

```powershell
.\netbsd\smoke.ps1 -Reboot
.\netbsd\smoke.ps1 -Shell
.\netbsd\console.ps1
```

The [smoke script](netbsd/smoke.ps1) boots the pinned kernel and disk
on [QEMU with OpenSBI](netbsd/reference.py), then runs two rounds on
each Misa backend. QEMU uses one hart, 128 MiB, modern virtio-mmio,
`-icount shift=3` and a temporary overlay. It contributes no timings.

- `-Reboot` checks the writable root, distinct shell and child PIDs, a
  synced file and a temporary file. The second boot must recover the exact
  contents, find no temporary file and power off. Misa checks virtio
  reads, writes, flushes and errors at both resets.
- `-Shell` runs the original disposable child-process and poweroff check.
- The [console test](netbsd/console.ps1) uses real key events in an
  isolated working directory. It checks multiple reboots, lock contention,
  reopening without the seed on a different backend, cancellation rollback
  and console mode restoration.

With prepared images, run the automated sessions offline on Misa alone.

```powershell
cargo run --locked --release -- netbsd target/misa-netbsd/netbsd-GENERIC64 --smoke --backend all
cargo run --locked --release -- netbsd target/misa-netbsd/netbsd-GENERIC64 --smoke --disposable --backend all
```

`--shell` and `--smoke` default to shadow. Choose one backend for live
input. Smoke tests and benchmarks always use private copies of the seed.
Automated boots allow 300 seconds and 16 MiB of output per boot.
`--backend all` compares serial bytes, registers, CSRs, devices, virtual
time, all RAM and complete disk bytes at each corresponding reset.
Find `serial.log` and `status.txt` under `target/misa-netbsd/<backend>/`
and subsequent boots under `boot-2/`, `boot-3/` and so on. Release checks
archive both rounds under `target/misa-netbsd/smoke/`.

### Measure NetBSD boot and memory

**Rebuild the disk when upgrading from v0.10.2.** The old image
lacks `/bin/misa-workload`.

```powershell
.\netbsd\build.ps1 -Rebuild
.\netbsd\smoke.ps1 -Bench
cargo run --locked --release -- netbsd target/misa-netbsd/netbsd-GENERIC64 --disk target/misa-netbsd/rootfs.img --bench
```

The smoke script checks the workload on QEMU with OpenSBI and runs the
three-round Misa comparison. Once the images are ready, the Cargo command
works offline. Add `--quick` to run just the shorter comparison on Misa.
You can also run `/bin/misa-workload` directly at the single-user prompt.

The [runner](src/rv64/netbsd/measure.rs) rotates shadow, TLB64, TLB256 and
TLB1024 through one checked warm-up and 11 measured rounds. Each trial
starts a new WHP partition with one hart, 128 MiB of RAM and a private disk.
Boot time runs from first guest entry to the first validated `# ` prompt
on the original read-only mount. The benchmark skips writable root setup.
The [shared loop](linux/memory.h) initializes 2,048 pages, shuffles their
indices and makes 256 passes in that order. Only the interval between
`MISA memory begin` and `MISA memory end` is timed. The process prints
`MISA memory ba250d9a` after folding the final page values into the checksum.
The shell must confirm a successful exit and return to the prompt before
Misa requests poweroff.

The runner compares CPU state at the timing boundaries and checks final
guest state, device activity, virtual time, serial bytes, RAM and disk
contents across backends. Find host metadata, raw nanoseconds, phase
counters, quartiles and a Markdown comparison under
`target/misa-bench/netbsd/`. Each boot has a transcript and status under
`logs/<round>/<backend>/`. Quick runs use the separate `quick/` directory.
See the [v0.10.3 results](benchmarks/v0.10.3/report.md) for the timing
boundaries and interpretation of paired differences.

### Measure NetBSD block reuse

```powershell
.\netbsd\smoke.ps1 -CompareCache
cargo run --locked --release -- netbsd target/misa-netbsd/netbsd-GENERIC64 --disk target/misa-netbsd/rootfs.img --bench --compare-cache
```

Disk-backed NetBSD sessions use `reuse` by default, including `--shell`,
`--smoke` and ordinary `--bench`. The v0.10.3 kernel and disk still work.
The smoke script checks the same workload under QEMU and runs the quick
comparison on Misa. The Cargo command runs the full comparison offline
with prepared images. Add `--quick` for three measured rounds.

| Configuration | x64 code | L2 index | Instruction snapshots | Extra partition storage |
| --- | ---: | ---: | ---: | ---: |
| `classic` | 1 MiB | — | — | — |
| `large` | 6 MiB | Unused | Unused | 8 MiB |
| `reuse` | 6 MiB | 1 MiB | 1 MiB | 8 MiB |

All three use the same 4,096-entry first-level dispatch table (L1).
The two larger configurations map the same extra storage beyond the
128 MiB guest RAM. Only `reuse` populates the second level (L2).
The [host](src/whp/cache.rs) publishes the index and snapshots read-only
to the virtual processor and maps generated code read-only and executable.
Each new partition starts empty.

On an L1 miss the [RV64 runtime](src/runtime/rv64.rs) hashes the halfword
address into 65,536 slots. A candidate must match the full virtual PC,
Bare or Sv39 addressing and the compressed instruction setting. A fresh
instruction fetch checks the current mapping, privilege and execute
permission and updates the accessed bit. If every instruction byte
matches, the runtime restores L1 and executes the block inside WHP.
Changed code goes to the translator. Failed fetches take the normal
trap path. Both successful dispatches and failed fetches cost one tick.

Fences and address-space changes still invalidate L1. A split instruction
and a block shortened by a trailing split prefix stay in L1 only.
Recycling code or snapshot storage clears both levels. Diskless boots
and the standalone RV64 runners retain `classic`.

The [comparison](benchmarks/v0.10.4/report.md) rotates backend order and
runs the three configurations consecutively for each backend, rotating
which runs first. It checks one warm-up and measures 11 rounds. Each
round compares architectural state and device activity at each timing
boundary and checks final serial bytes, RAM and disk. Paging work must
also match between configurations on the same backend.

Find results in `target/misa-bench/netbsd/compare-cache/` or its `quick/`
subdirectory. Look for transcripts and status files under
`logs/<round>/<backend>/<cache>/`.
The summary pairs each candidate with its control in the same round.
Only the full comparison evaluates the release target. On every backend
the median time to the prompt with reuse must fall at least 20% below
classic and finish strictly below large.

### Check the diskless console and timer

Run the original kernel-only check without preparing the FFS image.

```powershell
.\netbsd\smoke.ps1
```

The [smoke script](netbsd/smoke.ps1) downloads the stock
[NetBSD 11.1 GENERIC64 kernel](https://cdn.netbsd.org/pub/NetBSD/NetBSD-11.1/riscv-riscv64/binary/kernel/),
checks the pinned [archive SHA-512](https://cdn.netbsd.org/pub/NetBSD/NetBSD-11.1/riscv-riscv64/binary/kernel/SHA512)
and verifies the decompressed ELF's SHA-256. The reference boot uses
the [same Docker Buildx setup](#check-the-same-elf-on-qemu) as the standalone
supervisor. QEMU runs one hart with 128 MiB, OpenSBI and `sstc=false`.
The script checks the boot registers, console and execution trace through
`riscv_timer_intr` and `hardclock`. A ten-second timeout ends the diskless
reference boot, which otherwise waits for a root device.

Misa boots the same ELF twice per backend. Look for `NetBSD 11.1 (GENERIC64)`,
`com0: console`, `com0: interrupting on plic0 irq 10` and `Timer handled`.
The script verifies that the timer was rearmed from the [kernel handler](https://github.com/NetBSD/src/blob/netbsd-11/sys/arch/riscv/riscv/clock_machdep.c)
and execution returned to the interrupted PC. Find both rounds of serial
logs and CPU/device status alongside `qemu.log` in a timestamped directory
under `target/misa-netbsd/smoke/`. QEMU has its own clock and device tree.

Once the kernel is available, run Misa alone without Docker or a network connection.

```powershell
cargo run --locked --release -- run-s target/misa-netbsd/netbsd-GENERIC64 --machine rv64-sbi --stop-after-timer --backend all
```

This check ends before userspace. The `run-s` command keeps the board diskless.

## Boot Linux

The default architecture is RV32. For the Versatile/PB shell, see
[Boot ARM Linux](#boot-arm-linux).

From the repository root in PowerShell, build the kernel and pristine root
filesystem, then start a shell. The [build](linux/build.ps1) needs
`curl.exe`, network access and Docker Buildx for Linux x86-64 containers.
It uses the Windows Docker CLI when available and otherwise calls Docker in
the default WSL2 distribution. Only the build uses Docker.

```powershell
.\linux\build.ps1
cargo run --locked --release -- linux target/misa-linux/Image
```

The first build compiles a cross toolchain and can take several minutes.
**Rebuild the image when upgrading from v0.3.1.** The v0.4 kernel supports
both the writable disk and the RAM-only shell. When upgrading from v0.4.0,
keep the existing kernel, disk seed and managed disk.

At the `misa#` prompt, try the following commands.

```sh
echo hello >/root/greeting
echo temporary >/tmp/note
reboot
```

After Linux returns to the prompt, `cat /root/greeting` prints `hello`
and `/tmp/note` is gone. Use `exit` or `poweroff` for a clean shutdown.
The shell runs as root. It supports the arrow keys, Backspace and Ctrl+C.
A live session needs a Windows console and one backend.

### Where files live

On first use, Misa copies `rootfs.ext2` from beside the kernel to
`.misa/rootfs.ext2` under the working directory. All four backends share
that 32 MiB disk. Misa opens the file exclusively through each reboot.
Git ignores it and `cargo clean` leaves it in place. Rebuilding the guest
updates the seed only. To start over, shut down and move your managed disk
to a backup location before starting Misa again.

**Use Ctrl+] only to abandon a stuck session.** Cancellation skips Linux
shutdown. Ext2 has no journal. Misa checks the superblock and refuses to
open an unclean or incompatible image. For recovery, stop Misa, back up
the image, then run `wsl.exe --exec /sbin/e2fsck -f .misa/rootfs.ext2` from the
same directory with e2fsprogs installed in WSL. Review the proposed repairs.
An interrupted session may lose data.

### Linux modes

| Command after `misa linux <Image>` | Behavior |
| --- | --- |
| No flag or `--shell` | Boot the managed disk into ash. |
| `--save <file>` | [Boot a private copy](#save-and-resume-linux) and enable F12 to save and exit. |
| `--bench --compare-checkpoint` | [Measure full and incremental checkpoints](#measure-linux-checkpoints). |
| `--ram-only` | Boot the embedded RAM filesystem. All files disappear on reset. |
| `--timer` | Stop at the first verified timer enable without opening a disk. |
| `--smoke` | Test a guest reboot using a private disk copy. |
| `--smoke --ram-only` | Run the original RAM shell checks. |
| `--bench` | Measure boot, memory, writes and reads on all four backends. |
| `--bench --compare-cache` | Compare the original dispatcher and Linux block reuse on each backend. |
| `--bench --compare-whp-counters` | [Measure WHP counters](#measure-whp-execution-costs) with the default cache. |

The default RAM size is 128 MiB. Set `--ram` to 64 through 512 MiB in
4 MiB increments. The default backend is `shadow`. Select `tlb64`,
`tlb256`, `tlb1024` or, for unattended runs, `all`. The Linux benchmark
uses all four backends and 128 MiB. Each trial starts with a fresh
partition and its own temporary disk. Tests and measurements leave both
the managed disk and the build seed unchanged. Linux block reuse reserves
an extra 8 MiB per partition outside guest RAM. Reboot starts with empty
translation caches.

### Boot checks

```powershell
cargo run --locked --release -- linux target/misa-linux/Image --timer --backend all
cargo run --locked --release -- linux target/misa-linux/Image --smoke --backend all
.\linux\smoke.ps1
```

The [release smoke test](linux/smoke.ps1) verifies both artifact digests,
runs the WHP Linux tests and checks timer initialization on every backend.
It runs two RAM sessions and two disk reboot pairs per backend. Every
boot checks the kernel banner, SBI TIME and DBCN, a non-identity Sv32
instruction fetch, clocksource registration and supervisor timer setup.

The shell test waits for `hvc0`, PID 1 and the prompt. It starts a child
shell, checks its PID, hashes a file in `/tmp`, and requires at least
10 million guest ticks and one delivered timer interrupt during `sleep 1`.
Disk sessions also check the root mount against the device number of
`vda`, write and sync a unique file, and request `reboot`. A fresh guest
checks the file contents and SHA-256 digest, verifies that the temporary
file disappeared and powers off. The host requires a clean ext2 superblock
after each shutdown or reboot.

Each run writes `serial.log` and `status.txt` to
`target/misa-linux/<backend>/`. Subsequent boots use `boot-2/`, `boot-3/`
and so on. Diagnostics include the PC, CSRs, execution counters, MMIO
exits, interrupts, block requests and transferred bytes. The `cache` line
counts second-level probes, hits, source mismatches and rejected fetches.
The script archives the logs under `target/misa-linux/smoke/<run>/`.
Timer checks have a 120-second timeout. Each automated boot and live
shell startup has 300 seconds. After the live prompt appears there is
no time limit.

### Reproduce the Linux comparison

```powershell
cargo run --locked --release -- linux target/misa-linux/Image --bench
```

The [Linux benchmark](src/linux/measure.rs) discards one warm-up round
and rotates backend order over 11 measured rounds. Use `--quick` for
three measured rounds. A [static helper](linux/workload.c) updates a
shuffled sequence of 2,048 pages, writes and syncs a 1 MiB file, and reads
it back after reboot. Host wall time excludes partition creation and disk
copying. Guest counters are collected at the same serial boundaries.
The guest page cache starts empty after reboot. Windows can still cache
the backing file.

Find `host.json`, `samples.csv`, `summary.csv` and per-boot logs in
`target/misa-bench/linux/` or its `quick/` subdirectory. The
[reference report](benchmarks/v0.4.0/report.md) explains the timing
boundaries, checks and paired differences.

### Measure Linux block reuse

```powershell
cargo run --locked --release -- linux target/misa-linux/Image --bench --compare-cache
```

This [paired benchmark](benchmarks/v0.4.1/report.md) runs two trials per
backend in each round. The `classic` trial uses the v0.4.0 dispatcher and
1 MiB code cache. The `reuse` trial uses the default Linux configuration.
The order within each pair reverses every round. Each trial boots a private
disk, runs the same workload, reboots, verifies the file and powers off.
Misa compares guest registers, trap state, virtual time, block counts,
interrupts and device counters at the measured boundaries.

Results go to `target/misa-bench/linux/compare-cache/`. Add `--quick`
for three measured rounds under `quick/`. The summary reports quartiles
for each variant and for same-round differences (reuse minus classic).
The percentage reduction compares the two medians. In `samples.csv`,
`code_flushes` counts cache evictions and `flushes` counts virtio flushes.

### Rebuild the guest

The [Dockerfile](linux/Dockerfile) verifies Linux 6.12.123, the GCC 14.2.0
kernel toolchain and Buildroot 2025.02.21 by SHA-256. It uses a pinned
Debian image, dated package snapshot and fixed build metadata.
[Buildroot](linux/buildroot.config) compiles a separate RV32IMA ILP32
musl toolchain, [static BusyBox](linux/busybox.config) and the workload
helper. Both executables use little-endian ELF32 with soft-float ILP32,
M, A, Zicsr and Zifencei. Neither requires compressed instructions, an
FPU or a dynamic loader.

The [kernel configuration](linux/misa.config) builds in the drivers and
an [initramfs](linux/initramfs.list) with `/ram-init`. The
[disk builder](linux/rootfs.sh) uses the same manifest, a sorted tar
archive, fixed timestamps and genext2fs. It installs `/init` on disk and
runs a read-only filesystem check. [Guest init](linux/init) mounts
devtmpfs, procfs, sysfs and a temporary filesystem for `/tmp`, then
hands PID 1 to BusyBox init.

Find `Image`, `rootfs.ext2`, `System.map`, BusyBox, ELF reports,
resolved configurations and `SHA256SUMS` in `target/misa-linux/`.
Run `.\linux\build.ps1 -Rebuild` to recompile with cached toolchains.
Compare both image digests before and after.

### Linux platform

- The [loader](src/linux.rs) accepts a little-endian, uncompressed RISC-V
  Image with header version 0.2 and a 4 MiB load offset. Hart 0 starts
  in Bare S-mode at `0x00400000`, with interrupts disabled, `a0 = 0` and
  `a1` pointing to the device tree 2 MiB below the end of RAM. The first
  4 MiB are reserved.
- The kernel uses `earlycon=sbi console=hvc0 loglevel=8`. Disk boots add
  `root=/dev/vda rootfstype=ext2 rw rootwait init=/init`. RAM boots use
  `rdinit=/ram-init`. The embedded archive omits `/init` so Linux mounts
  the requested disk before starting userspace.
- The [shared SBI implementation](src/sbi.rs) provides v2.0 BASE, TIME,
  DBCN and SRST. DBCN supports byte and buffer writes and nonblocking
  reads into checked physical buffers. User environment calls trap.
  Cold and warm reboot both recreate the CPU, RAM, translation caches,
  timer and devices, retaining the disk.
- The [PLIC](src/rv32/plic.rs) at `0x30000000` routes source 1
  to supervisor external interrupt 9. The [virtio-mmio block device](src/devices/block.rs)
  at `0x30400000` supports a single split queue of up to 128 direct
  descriptors, 512-byte sectors, synchronous reads, writes and flushes.
  Aligned word MMIO follows the guest's page permissions and never
  populates shadow mappings or software TLB entries. DMA is confined to
  guest RAM while the virtual processor is stopped.
- Virtual time advances one tick per executed block, including cache hits.
  Translation misses and host exits add no ticks. Linux reads `time` and
  `timeh`, grants user reads through `scounteren.TM`, and sets absolute
  SBI deadlines on a 10 MHz timebase. The dispatcher checks interrupts
  between blocks. External interrupts take priority over timers. A
  locally enabled pending interrupt wakes `WFI` even when SIE is clear.
  Otherwise an enabled timer can advance time to its next finite deadline.
  Diagnostics count skipped idle ticks separately.

## Boot ARM Linux

**Rebuild when upgrading from v0.6.x for disk boots.** Build the kernel,
embedded BusyBox and 32 MiB ext2 seed with Docker Buildx, then start the
shell from a Windows console. The first build also compiles an ARM musl
toolchain. Existing v0.7.0 kernels, seeds and managed disks work unchanged.
Rebuild to add the separate [disk benchmark](#measure-arm-linux-disk-sessions).

```powershell
.\linux\build.ps1 -Arch arm
cargo run --locked --release -- linux target/misa-linux/arm/Image --arch arm
```

At the `misa#` prompt, save a file and reboot.

```sh
echo hello >/root/greeting
echo temporary >/tmp/note
reboot
```

After the second prompt, `cat /root/greeting` prints `hello` and
`/tmp/note` is gone. Type `exit` or `poweroff` to shut down cleanly.
Run the same command with `--backend tlb256` to read the saved file
in another process. The shell runs as root on `ttyAMA0`. Arrow keys,
Backspace and Ctrl+C work in ash.

### ARM disk and recovery

On first use, Misa copies `rootfs.ext2` from beside the ARM kernel to
`.misa/arm/rootfs.ext2` under the working directory. Both ARM backends
share this disk. Misa holds it open exclusively across guest reboots.
An existing disk opens without the seed. Rebuilding updates the seed
and leaves both managed disks alone. RV32 uses `.misa/rootfs.ext2`.

**Use Ctrl+] only to abandon a stuck session.** Cancellation skips the
guest shutdown hook and can leave ext2 unclean. Misa refuses to replace
an unclean or incompatible disk. Stop Misa and back up the image before
attempting recovery. With e2fsprogs installed in WSL, run
`wsl.exe --exec /sbin/e2fsck -f .misa/arm/rootfs.ext2` and review the
proposed repairs. To start over, move the managed disk to a backup
location and launch again with the seed present.

### ARM Linux modes

ARM uses 128 MiB of RAM and defaults to shadow paging. Select
`--backend tlb256` to use the software TLB. The default mode and `--shell`
both open the managed disk. `--smoke` uses a private copy of the seed
for each backend. Add `--ram-only` to either mode for a disposable shell.
Use `--save <file>` for a [private shell with F12 checkpointing](#save-and-resume-linux).
Use `--bench --compare-checkpoint` to [measure capture and restore](#measure-linux-checkpoints).
The timer check and `--bench --compare-cache` run without a disk.
Use `--bench` alone for the paired disk benchmark.
Use `--bench --compare-reboot-cache` to [compare cold and warm disk reboots](#measure-arm-linux-reboot-reuse).
Use `--bench --compare-shadow-roots` to [measure ARM shadow paging](#measure-arm-shadow-paging)
on both RAM and disk workloads.
Use `--bench --compare-whp-counters` to [sample WHP counters](#measure-whp-execution-costs)
on disk or add `--ram-only` to measure the RAM shell.
Use `--backend all` with `--timer` or `--smoke`. Both backends use
[translated block reuse](#arm-linux-translation-cache) by default.

```powershell
cargo run --locked --release -- linux target/misa-linux/arm/Image --arch arm --timer --backend all
cargo run --locked --release -- linux target/misa-linux/arm/Image --arch arm --smoke --ram-only --backend all
cargo run --locked --release -- linux target/misa-linux/arm/Image --arch arm --smoke --backend all
.\linux\smoke.ps1 -Arch arm
```

The [timer check](src/arm/program/linux.rs) stops when the kernel clears
its first delivered SP804 interrupt. The shell check continues past this
point and waits for the full PL011 console, PID 1 and the prompt. It
verifies distinct shell and child PIDs, the SHA-256 digest of `abc` in
`/tmp/misa-test`, and at least one million guest ticks and one timer
interrupt during `sleep 1`. RAM smoke then powers off. Disk smoke also
checks the writable `vda` mount, saves a unique value in `/misa-persist`,
syncs it and reboots. It verifies the contents and SHA-256 against the
first boot, checks that `/tmp/misa-test` disappeared and powers off.

The [release checks](linux/smoke.ps1) verify artifact digests, run the
platform tests and run two timer boots, two RAM sessions and two disk
reboot pairs per backend. The script compares timer and RAM transcripts
byte for byte and checks the seed and managed disks for changes.
Inspect `serial.log` and `status.txt` under `target/misa-linux/arm/<backend>/`.
Subsequent boots use `boot-2/`, `boot-3/` and so on.
The script archives each attempt under `target/misa-linux/arm/smoke/`.
Status includes CPU and fault state, translations, timer and UART activity,
idle ticks, session progress, PIDs, reboot and poweroff flags, block IRQs,
reads, writes, bytes, flush requests and I/O errors. The `cache`
line reports L2 probes, hits, source mismatches, rejected fetches, index
replacements and flushes caused by full code or snapshot storage.
Timer checks have 120 seconds. Automated sessions and live startup have
300 seconds per boot.
There is no time limit after the live prompt appears.

The [build](linux/Dockerfile) pins Linux 6.12.123 and GCC 14.2.0 for
`arm-linux-gnueabi`. [Buildroot 2025.02.21](linux/arm-buildroot.config)
builds a static, little-endian ARMv5TE EABI5 BusyBox with software floating
point. The [kernel](linux/arm.config) embeds the shared [initramfs](linux/initramfs.list)
with an ARM [inittab](linux/arm-inittab). The [disk builder](linux/rootfs.sh)
installs the same ARM userspace as a writable root with `/init`.
Find `Image`, `rootfs.ext2`, `benchmark.ext2`, `System.map`, BusyBox,
both ELF reports, resolved configurations and `SHA256SUMS` in
`target/misa-linux/arm/`. Run `.\linux\build.ps1 -Arch arm -Rebuild`
to regenerate the artifacts with cached toolchains and compare digests.

### ARM Linux translation cache

ARM Linux starts with empty translation caches by default. The
[second-level cache](src/whp/cache.rs) occupies partition storage outside
the 128 MiB of guest RAM. Both layouts use 4,096 L1 slots and hash the
virtual PC and instruction set into 65,536 L2 sets.

| Mode | Ways per set | Index | Instruction snapshots | x64 code | Total |
| --- | ---: | ---: | ---: | ---: | ---: |
| Disk shell and disk smoke | 4 | 4 MiB | 4 MiB | 24 MiB | 32 MiB |
| RAM shell, RAM smoke and timer | 1 | 1 MiB | 1 MiB | 6 MiB | 8 MiB |

The four-way index updates a matching entry in place. A new entry uses
the first free way or replaces the oldest entry in a full set. ARM ELF
programs and register benchmarks keep their single-level dispatcher.

After an L1 miss, the [runtime](src/runtime/arm.rs) checks the full virtual
PC and ARM or Thumb state. It walks the current mapping and compares
every instruction byte in the block. An exact match restores the L1
entry inside WHP, even if the physical address changed. A denied fetch
takes a prefetch abort. Changed code goes back to the translator.

Instruction snapshots fit within a single 1 KiB subpage. A Thumb call
that crosses this boundary stays in L1 because the second halfword can
have different permissions or map to a noncontiguous physical address.
Exception entry, mode changes and CP15 maintenance still clear L1 as
before. Recycling code or snapshot storage clears L1 and the local L2.

### Measure ARM Linux disk sessions

```powershell
.\linux\build.ps1 -Arch arm
cargo run --locked --release -- linux target/misa-linux/arm/Image --arch arm --bench --quick
cargo run --locked --release -- linux target/misa-linux/arm/Image --arch arm --bench
```

The [paired benchmark](src/arm/program/linux/measure.rs) compares the
v0.7.0 8 MiB cache with the 32 MiB four-way cache on shadow and TLB256.
Each trial starts with a private copy of `benchmark.ext2` beside the
kernel. Only this seed contains the ARM [workload helper](linux/workload.c).
It writes 1 MiB in 4 KiB pieces, calls `fsync` and closes the file.
After a guest reboot the helper reads it back and verifies every word.
Neither managed disk is opened.

Session time starts just before creating the first partition and ends
after poweroff, host flush and clean ext2 verification. It includes both
boots, the reboot and file verification. Separate timings cover each boot
to the prompt, the write including sync, and the read before verification.
Reboot clears the guest page cache. Windows can cache the backing file.

One warm-up precedes 11 measured rounds with alternating backend and
variant order. The full run reports an error if either backend misses
the 20% median session time reduction. Use `--quick` for three measured
rounds with the same correctness checks and no timing requirement.
Find raw samples, quartiles, host metadata and per-boot logs under
`target/misa-bench/linux/arm/disk/` or its `quick/` subdirectory.
See the [reference results](benchmarks/v0.7.1/report.md).

### Measure ARM Linux reboot reuse

```powershell
cargo run --locked --release -- linux target/misa-linux/arm/Image --arch arm --bench --compare-reboot-cache --quick
cargo run --locked --release -- linux target/misa-linux/arm/Image --arch arm --bench --compare-reboot-cache
```

This comparison uses the [same disk workload](#measure-arm-linux-disk-sessions)
and private seed copies on shadow and TLB256. Both trials start with an
empty 32 MiB four-way cache. A cold reboot discards it. A warm reboot
keeps the first boot's L2 in memory and adds an empty 32 MiB cache for
new translations. Both recreate the partition, CPU, RAM, devices, L1
and data mappings. Shell sessions and other benchmarks stay cold.

On an L1 miss the [runtime](src/runtime/arm.rs) tries the new cache first.
If it finds no usable block, it checks the retained one. Both checks use
the current fetch permissions and compare the exact instruction bytes.
Only the new cache can receive translations or recycle storage. The
retained cache disappears at the end of the trial.

The full comparison requires a 20% reduction in median second-boot time
on each backend over 11 measured rounds after one warm-up. The `boot2`
interval starts at guest entry and ends at the validated prompt.
`reboot_to_prompt` also includes shutdown checks, partition teardown,
cache handoff and setup. The session timer covers the entire two-boot
workload. All three intervals overlap.

Use `--quick` for three measured rounds without a timing target. Both runs
require retained hits, fewer second-boot translations and matching guest
checkpoints, serial output and final private disks. Find samples, quartiles,
host metadata and per-boot logs under
`target/misa-bench/linux/arm/compare-reboot-cache/` or its `quick/`
subdirectory. See the [reference results](benchmarks/v0.8.2/report.md).

### Measure ARM Linux block reuse

```powershell
cargo run --locked --release -- linux target/misa-linux/arm/Image --arch arm --bench --compare-cache --quick
cargo run --locked --release -- linux target/misa-linux/arm/Image --arch arm --bench --compare-cache
```

The [RAM benchmark](src/arm/program/linux/measure.rs) runs shadow and
TLB256 with the classic 1 MiB code cache and with 8 MiB reuse. It rotates the
backend order and reverses each pair every round. One warm-up precedes
11 measured rounds, or three with `--quick`.

Boot time runs from first guest entry to the first validated `misa#` prompt.
Shell time covers creating a child process, writing and hashing a file,
and returning to the prompt. The remaining sleep and poweroff checks run
outside both intervals. The runner compares registers, CP15, virtual time
and device state at both prompts and shutdown, plus complete serial logs.

Find `samples.csv`, `summary.csv`, `host.json` and per-run logs under
`target/misa-bench/linux/arm/compare-cache/` or its `quick/` subdirectory.
The [reference report](benchmarks/v0.6.3/report.md) covers the combined
effect of block reuse and additional code capacity.

### Measure ARM shadow paging

```powershell
cargo run --locked --release -- linux target/misa-linux/arm/Image --arch arm --bench --compare-shadow-roots --quick
cargo run --locked --release -- linux target/misa-linux/arm/Image --arch arm --bench --compare-shadow-roots
```

The [comparison](src/arm/program/linux/measure/roots.rs) runs all four
configurations in rotating order. These labels identify trials in the
report. The public ARM backend names remain `shadow` and `tlb256`.

| Trial | Data mappings |
| --- | --- |
| `shadow` | v0.8.3 single root, cleared on every exception and context switch |
| `retained-4k` | Eight reusable roots with 4 KiB pages |
| `retained-2m` | Same roots with 2 MiB mappings for eligible ARM section pairs |
| `tlb256` | 256-entry software TLB |

Five [controlled loops](src/arm/program/linux/measure/roots/probes.rs)
measure SVC round trips, periodic timer interrupts, TTBR switches and
page traversals over contiguous and fragmented sections. The same command
runs the [RAM shell](#measure-arm-linux-block-reuse) with an 8 MiB L2
and the [two-boot disk session](#measure-arm-linux-disk-sessions) with
a 32 MiB L2. Each disk trial uses a private copy of `benchmark.ext2`
beside the kernel. Omit `--ram-only` and backend filters.

One warm-up checks all RAM at the end of each boot. All rounds compare
guest state, virtual time, serial output and final disk contents.
`--quick` runs three measured rounds. The full run uses 11 and prints
the result of the [release criteria](benchmarks/v0.8.4/report.md).
Running a benchmark never changes local settings. Find samples, quartiles,
host metadata and Linux logs under
`target/misa-bench/linux/arm/compare-shadow-roots/` or its `quick/` subdirectory.

### ARM Linux platform

The loader follows the [ARM boot protocol](https://docs.kernel.org/6.12/arch/arm/booting.html).
Supply the raw little-endian ARM Image produced above. The loader checks
its size and first two instructions. It starts one ARM926EJ-S in ARM state
at `0x00008000` with `CPSR = 0xd3`, the MMU and caches off, `r0 = 0`,
`r1 = 0xffffffff` and `r2 = 0x07e00000` pointing to a generated device tree.
The kernel command line starts with `earlycon=pl011,0x101f1000 console=ttyAMA0,115200 loglevel=8 sysctl.kernel.printk=5`.
Disk boots append `root=/dev/vda rootfstype=ext2 rw rootwait init=/init`.
RAM boots append `rdinit=/ram-init`.
Early boot stays verbose so Misa can verify the timer and console messages.
Before the shell starts, Linux limits console output to warnings and more
severe kernel messages. Notices such as `random: crng init done` stay in
the kernel log.

The [board model](src/arm_system/board.rs) implements a subset
of [Versatile/PB](https://github.com/gregkh/linux/blob/v6.12.123/arch/arm/boot/dts/arm/versatile-pb.dts).
It checks the guest's access permissions before each device operation.
Neither backend caches device pages. Fetches and page table walks require RAM.

| Device | Physical base | Boot behavior |
| --- | --- | --- |
| System registers | `0x10000000` | Board identification, Versatile reset and Misa poweroff |
| PL190 VIC | `0x10140000` | IRQ status, masking and routing |
| System controller | `0x101e0000` | Timer clock selection |
| Dual SP804 | `0x101e2000` | Clock events on IRQ 4 and a free-running clocksource |
| PL011 UART0 | `0x101f1000` | Early output, transmit status, receive FIFO and IRQ 12 |
| virtio-mmio block | `0x30400000` | Disk boots only, level-triggered IRQ 13 |

The [block device](src/devices/block.rs) uses the same synchronous
queue and DMA checks as RV32. The ARM refill helper pauses the VP for each
register access. The host limits DMA to guest RAM and updates the VIC
line before resuming the same translated block. The line stays asserted
until the driver acknowledges it.

One executed block advances virtual time by one microsecond, including
cache hits. Translation misses and host returns consume no ticks. Between
blocks the dispatcher checks the VIC and CPSR.I. IRQ entry saves CPSR,
banks LR as the interrupted PC plus four and selects vector offset `0x18`.
Linux switches back to SVC and masks IRQ 4 before its
[SP804 handler](https://github.com/gregkh/linux/blob/v6.12.123/drivers/clocksource/timer-sp804.c#L137-L147)
writes `0x101e200c`. The check requires this write for a delivered timer
event, the banner and a non-identity kernel fetch with the MMU enabled.

The [PL011 driver](https://github.com/gregkh/linux/blob/v6.12.123/drivers/tty/serial/amba-pl011.c)
uses programmed I/O. Transmit bytes drain immediately. The host keeps
excess input queued until the 16-byte FIFO has space. A receive threshold
or a timeout of 32 bit periods signals input, so even a single keystroke
can wake the guest. ARM926 wait-for-interrupt advances virtual time to
the next enabled device deadline. A pending interrupt prevents this
advance, and CPSR.I still controls exception delivery. Idle ticks are
counted separately from executed blocks.

The device tree connects the stock Linux
[syscon-poweroff driver](https://github.com/gregkh/linux/blob/v6.12.123/drivers/power/reset/syscon-poweroff.c)
to a Misa-specific register at `0x100001fc`. Linux reads zero and writes
the word `1` after shutting down devices. On reboot, the
[Versatile restart driver](https://github.com/gregkh/linux/blob/v6.12.123/drivers/power/reset/arm-versatile-reboot.c#L81-L90)
unlocks `0x10000020` and requests reset at `0x10000040`. Misa creates a
fresh WHP partition, CPU, RAM and devices. Only the
[reboot comparison](#measure-arm-linux-reboot-reuse) can retain L2.
For either operation, BusyBox syncs and remounts the disk read-only,
then prints `MISA root clean`.
The host flushes the file and verifies the ext2 superblock before continuing.

## Save and resume Linux

Start a disk-backed shell with a new checkpoint filename. Choose one
backend and the usual RAM size for the guest. These examples use RV32
and ARM respectively.

```powershell
cargo build --locked --release
.\target\release\misa.exe linux target/misa-linux/Image --save first.misa
.\target\release\misa.exe linux target/misa-linux/arm/Image --arch arm --save arm.misa
```

At the shell, try `echo hello >/tmp/note`. Press **F12** to save the running
guest and exit Misa. To continue from that point, start a new process.

```powershell
.\target\release\misa.exe linux --resume first.misa --save second.misa
```

Press Enter for a new prompt if the console is idle. `cat /tmp/note`
prints `hello`. F12 now creates `second.misa`. You can resume either file
again using `linux --resume <file>`. F12 is active only with `--save`.
Misa refuses to overwrite a file. If a write fails during the session,
correct the problem and press F12 again.

**Checkpoint sessions use a private disk.** The initial boot copies the
managed disk for that architecture, or the seed beside the kernel when
the managed disk is absent. A locked or unclean managed disk stops the
boot. Guest `reboot` keeps the private disk and clears RAM as usual.
Poweroff, `exit` and Ctrl+] discard any changes since the last save.
Ordinary shells continue to write to their managed disks.

Each file contains the original kernel for reboot, all RAM, the complete
32 MiB disk and the state needed to continue execution. Allow about
164 MiB for a 128 MiB guest. Resume uses the saved architecture, backend
and RAM size and requires the same Misa version. Omit the Image and
configuration flags. RAM-only sessions cannot be saved. Each run writes a
new serial transcript under `target/misa-linux/checkpoints/`.

**Only resume files you trust.** Checkpoints contain unencrypted guest
memory and disk contents. CRC32 detects accidental damage. A captured
filesystem can still be mounted, so its bytes belong with the saved
CPU and RAM. Keep the file intact.

The [checkpoint runner](src/linux/checkpoint.rs) stops at a dispatch
boundary after servicing device operations. On ARM, a synchronous virtio
access can return to Windows in the middle of a translated block.
Misa finishes the access and waits for the dispatcher to save the registers.
Restore creates a new WHP partition with empty translation caches, shadow
mappings and software TLBs. Time spent suspended adds no guest ticks.

## Measure Linux checkpoints

Use the same kernels and seeds as the existing disk comparisons. RV32
uses `rootfs.ext2` and ARM needs `benchmark.ext2`. Run each command by
itself on an x64 WHP host with dirty-page tracking.

```powershell
cargo build --locked --release
.\target\release\misa.exe linux target/misa-linux/Image --bench --compare-checkpoint
.\target\release\misa.exe linux target/misa-linux/arm/Image --arch arm --bench --compare-checkpoint
```

The [comparison](src/linux/checkpoint/measure.rs) takes two checkpoints
during the first boot. At the initial prompt the write command is queued.
After the synced 1 MiB write the reboot command is queued. Both commands
must run exactly once. RV32 also runs its 8 MiB memory workload before
the write. Each replay reboots, verifies the file and powers off.

The full trial copies all RAM and disk bytes. The incremental trial starts
from the installed kernel, device tree and pristine disk. It combines the
[WHP dirty bitmap](https://learn.microsoft.com/en-us/virtualization/api/hypervisor-platform/funcs/whvquerygparangedirtybitmap)
with host writes from DMA, SBI input and Sv32 fetches. A separate bitmap
tracks changed disk blocks. The second restore applies both sets of changes.
Incremental checkpoints stay in memory. The shell always uses a full file
and works without dirty tracking.

One warm-up and 11 measured rounds run on every supported backend at
128 MiB. Add `--quick` for three measured rounds. Find `samples.csv`,
`summary.csv`, `host.json` and serial logs under
`target/misa-bench/checkpoint/{rv32,arm}/` or its `quick/` subdirectory.
See the [reference results](benchmarks/v0.8.3/report.md) for timing
boundaries and replay checks.

## Measure WHP execution costs

Build the [RV32](#boot-linux) and [ARM](#boot-arm-linux) Linux images
and their disk seeds first. Use a release build and run one command at
a time. Add `--quick` for three measured rounds instead of eleven.

```powershell
cargo run --locked --release -- linux target/misa-linux/Image --bench --compare-whp-counters
cargo run --locked --release -- linux target/misa-linux/arm/Image --arch arm --bench --compare-whp-counters --ram-only
cargo run --locked --release -- linux target/misa-linux/arm/Image --arch arm --bench --compare-whp-counters
```

The [runner](src/linux/whp_bench.rs) discards one warm-up round. Each
round rotates the backend order and reverses the order of sampling off and
on within each pair. Both trials use 128 MiB of RAM and the same cache.
The flag requires `--bench` and excludes `--compare-cache`.

| Workload | Cache | Phases |
| --- | --- | --- |
| [RV32 disk](#reproduce-the-linux-comparison) | 8 MiB reuse | Boot, memory, write, read after reboot |
| [ARM RAM](#measure-arm-linux-block-reuse) | 8 MiB reuse | Boot, shell |
| [ARM disk](#measure-arm-linux-disk-sessions) | 32 MiB four-way | Boot, write, second boot, read, complete session |

Each pair must agree on guest state, virtual time, software counters,
device activity and every byte of the serial logs. Disk trials also compare
the complete private disks after clean shutdown, outside the timers.
The managed disks stay closed.

Look under `target/misa-bench/whp/<workload>/` for `rv32-disk`, `arm-ram`
or `arm-disk`. Quick runs use a `quick/` subdirectory. Each directory
contains per-boot logs and three files.

- `host.json` records the build, cache layout and [host capabilities](https://learn.microsoft.com/en-us/virtualization/api/hypervisor-platform/funcs/whvgetcapability).
- `samples.csv` records the existing workload interval (`elapsed_ns`),
  wall time including both measurement boundaries (`inclusive_ns`) and
  time spent reading counters (`query_ns`). ARM disk session time already
  includes all boundary reads, partition setup, reboot and disk checks.
  The session row overlaps the individual phases.
- `summary.csv` reports inclusive time quartiles, same-round differences
  (on minus off), the median of paired percentage changes, median query
  time and median WHP counters. Positive changes mean sampling took longer.

The [sampler](src/whp/counters.rs) reads VP 0 while stopped at phase
boundaries. It measures each boot against its own baseline and sums the
two complete VP intervals for an ARM disk session. The [WHP API](https://learn.microsoft.com/en-us/virtualization/api/hypervisor-platform/funcs/whvgetvirtualprocessorcounters)
reports total runtime, hypervisor runtime, events and individual intercept
counts and times. These times can overlap. All time columns use nanoseconds.
`NA` marks a disabled or unavailable reading. Check `counter_status` for
the reason. A missing reading in any round makes its summary median
unavailable. A reported zero stays zero.

`local_x64_faults` counts faults handled by the partition's x64 page-fault
handler. The `guest_*` columns count delivered RV32 instruction, load and
store page faults or ARM prefetch and data aborts. WHP separately reports
`vp_page_faults`, `intercept_page_faults` and `intercept_nested_page_faults`.
`whp_returns` counts returns to the Windows application. See the
[controlled fault checks and reference results](benchmarks/v0.8.1/report.md).

## Run a program with fixed mappings

For RV32, run the bundled checksum on all four backends.

```powershell
cargo run --release -- run tests/fixtures/checksum.elf --backend all
```

Expect `result = 0x6b5ad6ad` on each backend. The [example](tests/fixtures/checksum.rs)
uses a stack slot and a zero-initialized accumulator. It calls a function
on another page, rotates the accumulator left by five bits before adding
each byte from 0 through 255, then returns and reports the result.

Use `misa run program.elf` for the default shadow backend or add
`--backend tlb64`, `tlb256`, `tlb1024` or `all`. With `all`, Misa checks the
outcome, registers, PC, privilege, CSRs, reservation and all 4 MiB of RAM
across fresh partitions. Both RV32 ELF commands accept the same backend options.

### Guest contract

- Build a static little-endian ELF32 RISC-V executable for RV32IMA and ILP32
  (`ET_EXEC`, zero ELF flags). Supply your own entry point. Dynamic loading,
  TLS, Linux system calls and runtime relocations are unsupported.
- The [loader](src/elf.rs) maps `PT_LOAD` segments at their virtual addresses,
  copies file bytes and zero-fills the rest. Use separate 4 KiB pages for
  each segment and match file and virtual page offsets. Supported permissions
  are R, RW, X and RX. The aligned entry instruction must be in executable
  file data. The program runs in S-mode with fixed Sv32 mappings, SUM and
  MXR clear, and no access to privileged instructions or CSRs.
- The image, page tables and 64 KiB stack share 4 MiB of guest RAM.
  The stack grows down from `sp = 0x80000000` with one unmapped guard page
  below it. All other integer registers start at zero.
- To finish, place the unsigned 32-bit result in `a0`, set `a7 = 0x4d495341`
  and execute `ECALL`. Misa prints the full value and exits successfully.
  Other environment calls, breakpoints and faults stop the program, report
  the guest PC, `scause` and `stval`, and return a failing process status.

## Run an RV64 program

```powershell
cargo run --locked --release -- run tests/fixtures/rv64-checksum.elf --backend all
```

Expect `result = 0x7bdef7bdef7bdeef` on all four backends. The
[Rust example](tests/fixtures/rv64-checksum.rs) starts at
`0x0000000100010000`, saves a zero-initialized seed on the stack and
calls a function on the next page. For each byte from 0 through 255 it
rotates the 64-bit accumulator left five bits and adds the byte.

To try word and doubleword atomics, run

```powershell
cargo run --locked --release -- run tests/fixtures/rv64-atomics.elf --backend all
```

Expect `result = 0x000000018000002a` on each backend. The
[atomic example](tests/fixtures/rv64-atomics.rs) adds 42 to an
`AtomicU32` initialized to `0x80000000`. It uses the new count as the low
half of an `AtomicU64`, checks that a second compare-exchange with the
old expected value fails, executes `FENCE.I` and returns the stored value.

To run the same Rust source with compressed instructions enabled, use

```powershell
cargo run --locked --release -- run tests/fixtures/rv64-atomics-c.elf --backend all
```

Both builds return `0x000000018000002a`. The [v0.9.2 comparison](ROADMAP.md#v092--run-freestanding-rv64imac-programs-complete)
measures guest code size and generated x64 bytes separately.

To try single and double precision with the LP64D calling convention, run

```powershell
cargo run --locked --release -- run tests/fixtures/rv64-float.elf --backend all
```

Expect `result = 0x4045200000000000` on each backend. The
[Rust program](tests/fixtures/rv64-float.rs) computes `1.5 × 4 + 0.5` in
single precision, widens 6.5 to double precision and squares it. It sets
`frm` to round upward, converts 42.25 to the integer 43 and checks that
only the inexact flag is set. It returns the original 64 bits of 42.25.
The [v0.9.3 results](ROADMAP.md#v093--run-freestanding-rv64gc-programs-complete)
include the translated code size and WHP return count.

Use `misa run program.elf` for shadow paging or select `--backend tlb64`,
`tlb256`, `tlb1024` or `all`. The last option compares the outcome,
full PC, integer and floating-point registers, `fcsr`, reservation and
all guest RAM including page tables across independent partitions.

### RV64 guest contract

These defaults apply to `run`. See the [supervisor contract](#rv64-supervisor-guest-contract)
for the differences with `run-s`.

- Supply a static little-endian RISC-V ELF64 executable (`ET_EXEC`).
  The [ELF flags](https://docs.riscv.org/reference/abi/v1.0/riscv-elf-object-files.html)
  select LP64 (`0x0`), LP64F (`0x2`) or LP64D (`0x4`). All three can use
  F and D. Without `EF_RISCV_RVC`, instructions occupy four bytes and PCs
  must be word-aligned. Add `EF_RISCV_RVC` (`0x1`) to allow both 16-bit and
  32-bit instructions at any even address. Misa rejects all other flag
  combinations, including the quad-precision calling convention. The complete
  entry instruction must be in executable file data. Dynamic loading,
  TLS, runtime relocation and Linux system calls are unsupported.
- The [loader](src/rv64.rs) maps each `PT_LOAD` at its virtual address
  and zero-fills the bytes beyond the file data. Segments must occupy
  disjoint 4 KiB pages with matching file and virtual page offsets.
  Permissions are R, RW, X or RX. The low canonical half ends at
  `0x0000003fffffffff` and the high half starts at `0xffffffc000000000`.
- The image, three-level page tables and 64 KiB stack share 4 MiB of
  RAM. The stack grows down from `sp = 0x0000003ffffff000` with one
  unmapped guard page below it. All other integer registers start at zero.
  The hart runs in S-mode with fixed mappings, SUM and MXR clear.
- To finish, set `a0` to the unsigned 64-bit result, set
  `a7 = 0x000000004d495341` and execute `ECALL`. Other environment
  calls, breakpoints and faults report PC, `scause` and `stval` and fail
  the command. Execution is limited to 100,000 blocks.
- The [translator](src/rv64/jit.rs) supports `FENCE.I` in both modes.
  The [RV64C decoder](src/rv64/compressed.rs) expands the integer instructions
  and double-precision transfers in the
  [C extension](https://docs.riscv.org/reference/isa/v20260120/unpriv/c-st-ext.html).
  Hints act as no-ops. Illegal compressed instructions report their
  original 16 bits in `stval`. Misaligned data accesses trap.
  Privileged instructions trap under `run`.

### RV64 floating point

All 32 floating-point registers start with 64 zero bits. `f0` is writable.
Single-precision results have all ones in the upper 32 bits (NaN boxing).
Single-precision computations treat an incorrectly boxed operand as a
canonical quiet NaN. Stores and register moves preserve the raw payload,
including the low word of a malformed box.

All six Zicsr instructions can access `fflags` (CSR 1), `frm` (CSR 2) and
`fcsr` (CSR 3). They share one initially zero value. Bits 4–0 hold the
accrued flags and bits 7–5 select the dynamic rounding mode. Higher bits
read as zero and ignore writes. Access to any other CSR traps.
The [floating-point helper](src/rv64/float.rs) supports all five rounding
modes and starts with round to nearest, ties to even. A reserved rounding
mode traps as an illegal instruction when selected by an operation.
Arithmetic exceptions set sticky flags without trapping.

The [partition runtime](src/runtime/rv64.rs) executes register operations
using the [vendored SoftFloat core](vendor/softfloat-pure/README.md).
Successful operations continue in the same translated block. Generated
loads and stores use the same shadow and TLB paths as integer accesses,
including `C.FLD`, `C.FSD`, `C.FLDSP` and `C.FSDSP`. A committed
floating-point store clears an LR reservation.

### RV64 atomics and instruction fences

The [partition runtime](src/runtime/rv64.rs) executes [LR/SC and all nine
AMOs](src/rv64/atomic.rs) in both word and doubleword forms through the
Sv39 walker. Word operations use the low 32 bits of `rs2` and sign-extend
the returned word. With one hart and ordinary RAM, the
`aq` and `rl` bits need no additional synchronization.

LR reserves one naturally aligned physical word or doubleword, replacing
any previous reservation. SC requires the same physical address and width.
It returns zero on success or one on failure. Even a failed SC checks
write permission and sets the accessed and dirty bits on a permitted
translation. Every SC, committed store, AMO and trap clears the reservation.

`FENCE.I` ends the block and clears the instruction dispatch table so
the next instruction is fetched again. Data mappings, allocated code
storage and the reservation survive. Executable ELF pages remain immutable.

### RV64 address translation

For `run`, the host checks instruction fetches with the [Sv39 walker](src/sv39.rs)
and translates up to 64 instructions within one page. A 32-bit instruction
starting at page offset 4094 gets its own block. Misa checks execute
permission on both pages when execution reaches that instruction. If the
second fetch faults, the PC stays at the first halfword and `stval` points
to the second. A 16-bit instruction at that offset needs only the first
page. The dispatcher compares the entire 64-bit PC on a cache hit.

The partition uses the same walker for [data refills](src/runtime/rv64.rs).
The loader uses 4 KiB leaves. The first permitted access sets the
accessed bit. A store also sets the dirty bit before a writable
translation can be cached.

Generated code checks alignment and canonicality before using a data
address. Shadow paging maps the low 39 bits into a separate 512 GiB
x64 window at PML4 slot 1. The runtime and code cache stay in slot 0.
Directories and non-executable data mappings use an 8 MiB pool on demand.
If the pool fills, the handler checks each new access and retries it
through the direct mapping of the resolved RAM address. Software TLBs
use all 27 virtual page number bits, separate read and write tags, and a
64-bit address bias.

## Run an ARM program

```powershell
cargo run --locked --release -- run tests/fixtures/arm-checksum.elf --backend all
```

Expect `result = 0x6b5ad6ad` twice. The [Rust fixture](tests/fixtures/arm-checksum.rs)
reads a zero-initialized seed, saves it on the stack and calls a checksum
function on a second page. The loop loads each byte from 0 through 255,
rotates the accumulator left by five bits and adds the byte.

To try calls between ARM and Thumb, run the same [assembly program](tests/fixtures/arm-mixed.S)
from each entry point.

```powershell
cargo run --locked --release -- run tests/fixtures/arm-mixed-arm.elf --backend all
cargo run --locked --release -- run tests/fixtures/arm-mixed-thumb.elf --backend all
```

Each command prints `result = 0x0000002a` twice. A Thumb loop sums 6 down
to 1 and calls an ARM function on another page to double the sum. Both
paths check that r4 survives the nested calls and return through the stack.

The [DSP example](tests/fixtures/arm-dsp.S) uses ARM and Thumb multiple-register
transfers to copy two packed vectors on the stack.

```powershell
cargo run --locked --release -- run tests/fixtures/arm-dsp.elf --backend all
```

Expect `result = 0x8000002b` twice. ARM `SMULBB` and `SMLATT` compute
`3 × 6 + (−4) × (−6) = 42`. Then `QDSUB` doubles `0x40000000`, saturating
to `0x7fffffff` and setting Q. Subtracting that value from 42 gives the
result. The [tests](src/arm/program/tests/dsp.rs) also check Q and SP.
In [v0.5.3](ROADMAP.md#v053--general-multiple-register-transfers-and-armv5te-dsp-complete),
both backends executed three blocks with four WHP returns. The runner
reported 827 bytes of x64 code on shadow and 1,597 on TLB256.

ARM defaults to `shadow`. Use `--backend tlb256` for the software TLB or
`--backend all` to compare the outcome, r0–r14, PC, instruction set, NZCVQ
and all 4 MiB of RAM in fresh partitions. The [runner](src/arm/program.rs)
translates up to 64 instructions at a time, stopping at control transfers
and page boundaries. The dispatch key includes the instruction set so the
same address can execute in both states. The runner uses the memory-backed
register plan. The [register experiment](#compare-armv5te-register-mappings)
remains available separately.

### ARM guest contract

- Supply a static, little-endian ARM ELF32 `ET_EXEC` with EABI5 flags
  (`0x05000000` or `0x05000200`). In the [ELF entry point](https://github.com/ARM-software/abi-aa/blob/main/aaelf32/aaelf32.rst),
  bit 0 selects Thumb when set. Clear this bit to get the instruction
  address. Executable file data must contain the first halfword for Thumb
  or a word-aligned four-byte instruction for ARM. Dynamic loading, TLS, executable
  stacks, runtime relocations and Linux system calls are unsupported.
- Link `PT_LOAD` virtual addresses below `0x003ef000`. Use separate 4 KiB
  pages for each segment with matching file and virtual page offsets.
  Permissions may be R, RW, X or RX. The loader zero-fills the remainder
  of each segment. Unmapped pages and the guard page at `0x003ef000` fault.
- The 64 KiB stack grows down from `sp = 0x00400000`. All other general
  registers and NZCVQ start at zero. Code is immutable and word accesses
  must be aligned. The guest has no MMU or exception handler.
- Put the unsigned result in `r0`, set `r7 = 0x4d495341` and execute
  `SVC #0`. Other service calls, unsupported instructions, invalid targets,
  memory faults and exhaustion of the 100,000-block budget stop execution
  with a failing status and a diagnostic showing the guest PC and instruction set.

The [translator](src/arm/jit.rs) supports this ARM-state integer subset.

| Operation | Supported forms |
| --- | --- |
| Conditions | All ordinary conditions from EQ through AL, with NZCV updates |
| Data processing | `AND`, `EOR`, `SUB`, `RSB`, `ADD`, `ADC`, `SBC`, `RSC`, `TST`, `TEQ`, `CMP`, `CMN`, `ORR`, `MOV`, `BIC`, `MVN`. Rotated immediates, immediate and register shifts, `RRX` and PC-relative arithmetic |
| Integer operations | `CLZ`, `MUL`, `MLA`, `UMULL`, `UMLAL`, `SMULL`, `SMLAL` |
| Swap | `SWP` and `SWPB` exchange a register with writable RAM. Word swaps require alignment |
| Transfers | `LDR`, `STR`, `LDRB`, `STRB` with immediate or shifted register offsets, pre/post indexing and optional writeback. PC-relative operands use PC + 8 |
| Extra transfers | `LDRH`, `STRH`, `LDRSB`, `LDRSH`, `LDRD`, `STRD` with immediate or unshifted register offsets. Halfwords require two-byte alignment and doublewords require eight-byte alignment and an even register pair. `PLD` is a hint |
| Multiple transfers | `LDM` and `STM` with increment or decrement before or after (`IA`, `IB`, `DA`, `DB`), optional writeback and base r0–r14 |
| DSP | `QADD`, `QSUB`, `QDADD`, `QDSUB`, `SMULxy`, `SMLAxy`, `SMLALxy`, `SMULWy` and `SMLAWy` |
| Stack | `STMDB sp!`, `LDMIA sp!`, single-register saves and restores, including `LDR pc,[sp],#4` |
| Control | `B`, `BL`, `BX`, immediate and register `BLX`, and `SVC` |

The [Thumb decoder](src/arm/jit/thumb.rs) supports small functions and loops.

| Operation | Supported forms |
| --- | --- |
| Arithmetic | Low-register `MOVS`, `ADDS`, `SUBS` and `CMP` with register or immediate operands. High-register `MOV`, `ADD` and `CMP` excluding PC |
| Transfers | Word and byte loads and stores with immediate or register offsets. Literal `LDR` uses PC + 4 rounded down to a word boundary |
| Multiple transfers | `LDMIA` and `STMIA` with base and list registers r0–r7 |
| Stack | SP-relative word loads and stores, `ADD Rd,sp,#imm`, immediate SP adjustment, `PUSH` and `POP` of r0–r7 with optional LR on push or PC on pop |
| Control | Conditional and unconditional `B`, `BL`, `BX`, immediate and register `BLX`, and `SVC` |

For [calls between instruction sets](https://developer.arm.com/community/arm-community-blogs/b/architectures-and-processors-blog/posts/branch-and-call-sequences-explained),
use `BLX`. Immediate `BLX` switches state and `BL` preserves it. Register
`BX`, register `BLX` and loads into PC use bit 0 of the target,
just like the entry point. A target ending in binary `10` stops execution.
A Thumb immediate call counts as one instruction. If its second halfword
is on a non-executable page, the fault points to the first halfword and
LR stays unchanged.

#### Multiple-register transfers

The lowest numbered register goes to the lowest address, including in
decrementing modes. All addresses use the original base. A failed ARM
condition skips the entire instruction. The runner rejects empty lists,
stores of PC, loads of LR and PC together and privileged forms.

- Without writeback, ARM permits the base in the list. With writeback,
  `LDM` excludes the base. `STM` can include it only as the lowest numbered
  register and stores its original value.
- Thumb `STMIA` always writes back and follows the same store rule. Thumb
  `LDMIA` writes back unless the list includes the base. In that case,
  the loaded value stays in the base register.
- Each successful word takes effect immediately. A fault or invalid PC
  target suppresses final writeback and preserves completed transfers,
  including any load into the base. The diagnostic reports the original
  instruction PC and mode, along with the failing address or target.

#### ARMv5TE DSP arithmetic

The [DSP instructions](src/arm/jit/dsp.rs) preserve NZCV. `QADD` and `QSUB`
saturate to the signed 32-bit range. `QDADD` and `QDSUB` first double and
saturate the second source, then saturate the sum or difference. Either
stage can set the sticky Q flag.

Each `x` or `y` selects a signed bottom (`B`) or top (`T`) halfword.
`SMULWy` and `SMLAWy` take bits 47–16 of a signed word-by-halfword
product. `SMLAxy` and `SMLAWy` wrap the sum to 32 bits and set Q on
signed overflow. `SMLALxy` wraps at 64 bits and leaves Q unchanged.
DSP operands exclude PC and long accumulators require distinct registers.

Under `run`, Q stays set for the rest of the run, including across ARM/Thumb
calls. Use [`run-s`](#arm-supervisor-guest-contract) for status-register
access and privileged execution. Thumb-2 and AArch64 remain unsupported.

## Run a supervisor program

Use `run-s` with an [RV32](#rv32-example), [RV64](#rv64-example) or
[ARM](#arm-example) supervisor ELF. All three examples report 43 on
success and all ones if a guest-side check fails.
Use [`--machine rv32-sbi`](#rv32-sbi-machine) or
[`--machine rv64-sbi`](#rv64-sbi-machine) for a supervisor that expects
SBI services. The selected machine must match the ELF architecture.

### RV32 example

```powershell
cargo run --release -- run-s tests/fixtures/supervisor.elf --backend all
```

Expect `result = 0x0000002b` (43) on each backend. The
[supervisor fixture](tests/fixtures/supervisor.S) builds two Sv32 roots and
enters U-mode at `0x40000000` in each. The first program computes 10 + 1.
The second faults on its load at `0x40000004`. The supervisor maps the
missing data page, issues `SFENCE.VMA` and uses `SRET` to retry that load.
The program computes 40 + 2, patches its addition through a writable alias,
executes `FENCE.I` and repeats the calculation with 3.

### Supervisor guest contract

These defaults apply to RV32 `run-s` without a machine flag.

- Use the [RV32 static ELF32 format](#guest-contract). Link each nonempty `PT_LOAD` with
  `p_vaddr == p_paddr` inside `0x00000000..0x00400000` (end exclusive).
  Segments may share a page if their byte ranges are disjoint. RWX is
  also accepted. The aligned entry must lie in executable file data.
- Execution begins in S-mode at the ELF entry with `satp = 0` (Bare).
  All integer registers and supported CSRs start at zero. The loader
  zeroes RAM and copies the file data. The guest owns its stack, trap
  handler and page tables. In Bare mode all RAM is readable, writable
  and executable. Accesses outside RAM raise access faults.
- S-mode supports all six CSR instructions for `sstatus`, `stvec`,
  `sscratch`, `sepc`, `scause`, `stval` and `satp`. The writable status bits
  are SIE, SPIE, SPP, SUM and MXR. Trap vectors are direct, `sepc` and
  `stvec` are four-byte aligned, and ASID bits read as zero. Unsupported
  CSR accesses and privileged operations in U-mode raise illegal-instruction
  exceptions.
- Before the first write to `stvec`, exceptions stop the runner with a
  diagnostic. Writing zero installs a handler at address zero. On a trap
  the hart saves the PC, cause, fault value, prior privilege and interrupt
  enable state, then enters S-mode. `SRET` resumes at `sepc`.
- Only S-mode can report a result using `a7 = 0x4d495341`, `a0` and
  `ECALL`. U-mode calls always trap with cause 8. Other S-mode calls
  trap with cause 9.

### RV32 SBI machine

Run the included [supervisor](tests/fixtures/rv32-sbi.S) without a Linux
image, disk or build toolchain for the guest.

```powershell
cargo run --locked --release -- run-s tests/fixtures/rv32-sbi.elf --machine rv32-sbi --backend all
```

Each backend prints `Sv32 active` and `Timer handled`, then reports a
reboot request. The supervisor checks the boot registers and device tree
magic, installs a trap handler and jumps to an executable alias of its
code at a different virtual address. It sets an absolute SBI deadline,
waits with `WFI`, checks the interrupt cause and saved PC, disarms the
timer and returns with `SRET` before requesting a cold reboot.

The [RV32 SBI board](src/rv32.rs) is the diskless configuration used by
[RV32 Linux](#linux-platform). These changes to the default supervisor
contract apply with `--machine rv32-sbi`.

- RAM is 128 MiB. Identity-linked ELF segments, including zero-filled
  data, must fit in `0x00000000..0x07e00000` (end exclusive). The top
  2 MiB hold the generated device tree. The tree describes hart 0, Sv32,
  RAM and the 10 MHz clock. It omits Linux boot arguments, the low-memory
  reservation, the PLIC and the block device.
- Start in Bare S-mode at the ELF entry with interrupts disabled,
  `a0 = 0`, `a1 = 0x07e00000` and all other integer registers zero.
  The timer starts disarmed. The guest can use `sie`, `sip`, `scounteren`,
  `time`, `timeh` and `WFI`.
- Supervisor `ECALL` invokes SBI v2.0 BASE, TIME, DBCN or SRST. The
  private result call is unavailable. U-mode calls still trap. DBCN
  uses physical buffers. This command supplies no console input.
- The command exits successfully on the first normal SRST shutdown or
  reboot request. A failure reset, an unhandled exception or exhaustion
  of the 100,000-block budget fails the command. The [reset test](src/rv32/supervisor.rs)
  recreates the machine and boots the same ELF again.
- Shadow is the default. `--backend all` compares the reset request,
  console bytes, registers, virtual time, timer interrupts and RAM across
  shadow, TLB64, TLB256 and TLB1024.

### RV64 example

```powershell
cargo run --locked --release -- run-s tests/fixtures/rv64-supervisor.elf --backend all
```

Expect `result = 0x000000000000002b` (43) on each backend. The
[supervisor](tests/fixtures/rv64-supervisor.S) builds two Sv39 roots,
enables paging and jumps to a high-half alias of its code. Both roots
map the supervisor with 1 GiB leaves and give U-mode different code
at `0x0000000140000000`. The first user program converts 10 to double
precision and back, adds one and traps into the supervisor.

The second program faults on a load at `0x0000000140000002`. The handler
maps the missing page, executes `SFENCE.VMA` and retries with `SRET`.
The program computes 40 + 2, replaces the addition through a writable
alias and executes `FENCE.I`. Repeating the load and addition produces 43.
See the [v0.9.4 results](ROADMAP.md#v094--run-rv64gc-supervisor-programs-complete)
for translated code sizes and WHP returns.

### RV64 supervisor guest contract

These defaults apply to `run-s` without a machine flag. See the
[RV64 SBI machine](#rv64-sbi-machine) for the direct boot contract.

- Use the [RV64 ELF format](#rv64-guest-contract). Link nonempty `PT_LOAD`
  segments with identical physical and virtual addresses, including BSS,
  in `0x00000000..0x00400000` (end exclusive). Disjoint segments can
  share a page. RWX is permitted.
- Start one hart in Bare S-mode at the ELF entry. RAM starts zeroed
  except for the loaded bytes. All RAM is readable, writable and executable
  in Bare mode. Integer and FP registers, `fcsr`, `satp` and writable status
  bits start at zero. Supply a stack, page tables and trap handler.
- S-mode supports all six CSR operations on `sstatus`, `stvec`, `sscratch`,
  `sepc`, `scause`, `stval` and `satp`. Accessing these CSRs in U-mode or
  executing an unsupported privileged instruction raises an illegal-instruction
  exception.
- The [supervisor implementation](src/rv64/supervisor.rs) supports direct
  vectors and synchronous exceptions. Writing `stvec` installs a word-aligned
  handler, even at zero. Earlier traps terminate the command. Trap entry
  records the PC, cause and fault value, saves the previous privilege in
  SPP and copies SIE into SPIE before clearing SIE. `sepc` is halfword-aligned
  with RVC and word-aligned otherwise.
- `sstatus` exposes SIE, SPIE, SPP, SUM, MXR and FS. UXL reads as 2
  (64 bits). FS starts Off, so FP instructions and FP CSR accesses trap
  until enabled. The guest can set Initial, Clean or Dirty. A committed
  write to an FP register or FP CSR sets Dirty and SD, as does a newly
  accrued flag.
  Reading FP state or storing an FP register to memory leaves FS unchanged.
- Only S-mode can return a 64-bit result in `a0` through `ECALL` with
  `a7 = 0x000000004d495341`. Other S-mode calls trap with cause 9.
  U-mode calls always trap with cause 8. `SRET` restores privilege and
  interrupt enable state and resumes at `sepc`. Traps, `SRET` and accepted
  `satp` writes clear LR reservations. SBI, interrupts, timers and devices
  are unavailable.

#### RV64 supervisor address translation

`satp` supports Bare (mode 0) and Sv39 (mode 8), with ASID bits reading
as zero. Writes selecting other modes have no effect. The [walker](src/sv39.rs)
accepts aligned 4 KiB, 2 MiB and 1 GiB leaves. Each resolved physical
address must fit in 4 MiB of RAM, even within a larger mapping. Out-of-RAM
addresses raise access faults. Invalid PTEs, misaligned superpages,
noncanonical Sv39 addresses and denied permissions raise page faults.
SUM permits supervisor data accesses to user pages. S-mode cannot
execute user pages. MXR allows loads from execute-only pages.

The [partition runtime](src/runtime/rv64.rs) checks instruction fetches
on dispatch misses, including both halves of a split instruction. A
second-half fault records the instruction start in `sepc` and the
second address in `stval`. Each failed fetch consumes one of the
100,000 blocks. Only translation requests for valid fetches and terminal
stops return to the host.

Shadow and software TLB entries cover 4 KiB each. Every accepted
`satp` write, privilege change and `SFENCE.VMA` clears both instruction
dispatch and data mappings. The fence is global for all operand pairs.
Changes to SUM or MXR clear data mappings only. `FENCE.I` clears
instruction dispatch only. Shadow invalidation clears the used pool
pages and reloads CR3. `--backend all` compares the final PC, privilege,
CSRs, registers, reservation, outcome and all RAM across four partitions.

### RV64 SBI machine

```powershell
cargo run --locked --release -- run-s tests/fixtures/rv64-sbi.elf --machine rv64-sbi --backend all
```

Each backend prints `Sv39 active` and `Timer handled`, then reports a
shutdown request. The [supervisor](tests/fixtures/rv64-sbi.S) checks the
boot registers, device tree magic, zeroed BSS and SBI extension probes.
It maps RAM at its physical address and in the high half of Sv39, jumps
to the high alias and prints through a physical buffer. It waits with
global interrupts masked until the timer is pending, then enables
delivery and checks the saved PC and interrupt cause. The handler
disarms the timer and returns with `SRET`.

The [SBI board](src/rv64/board.rs) changes the default RV64
supervisor contract as follows.

- RAM spans `0x80000000..0x88000000` (end exclusive). The loader reserves
  the first 2 MiB for firmware and the final 2 MiB for the device tree.
  The [ELF loader](src/elf.rs) copies each `PT_LOAD` to `p_paddr`.
  The physical segments, including BSS, must fit in `0x80200000..0x87e00000`.
  Virtual ranges must be disjoint, as must physical ranges. The loader
  translates `e_entry` through its executable segment. For NetBSD this
  converts `0xffffffc000000000` to `0x80200000`.
- Hart 0 starts at the physical entry in Bare S-mode with interrupts
  disabled, `a0 = 0`, `a1 = 0x87e00000` and other integer registers zero.
  The tree describes the hart, local interrupt controller, ISA, Sv39,
  RAM, firmware reservation, 10 MHz timebase, PLIC and serial console.
- Misa supplies [SBI v2.0](src/sbi.rs) BASE, TIME, DBCN and SRST directly.
  DBCN checks the entire physical buffer and transfers up to 4,096 bytes.
  Legacy putchar preserves `a1`. HSM reports hart 0 as started. A self-IPI
  sets SSIP. RFENCE supports instruction fences and both supervisor address
  fence forms, conservatively invalidating the whole hart when selected.
  Unsupported calls return −2 in `a0`. U-mode calls trap.
- The [NS16550A](src/rv64/board/devices.rs) uses byte registers at
  `0x10000000..0x10000008`. Transmission completes immediately. The receiver
  holds one byte or 16 with FIFOs enabled, with a fixed one-byte trigger.
  Further input stays queued on the host. Receive and transmit-empty
  interrupts share [PLIC](src/plic.rs) source 10 in supervisor context 1.
- The NetBSD command adds a [virtio-mmio v2 disk](src/devices/block.rs)
  at `0x10001000..0x10002000` on source 1. One split queue supports direct
  descriptors, reads, writes, flush and device identification. DMA uses
  physical addresses relative to the RAM base of `0x80000000`.
- The PLIC accepts aligned words at `0x0c000000..0x0c400000`. The highest
  enabled pending priority wins a claim, with lower source IDs winning
  ties. Bare and Sv39 integer device transfers bypass data caches.
  Fetches, page tables, FP accesses and atomics require RAM.
- TIME accepts an absolute 64-bit deadline in `a0`. All ones disarms it.
  The clock starts at zero and advances one tick per block, including
  failed fetches. Translation requests and host service time add no ticks.
  S-mode `rdcycle` reads this virtual clock. `scounteren.TM` permits U-mode
  reads of `time`. With `sie.STIE` set, `WFI` skips ahead to an armed
  deadline unless another enabled interrupt is pending. Global masking
  prevents delivery but allows wakeup.
- The [dispatcher](src/runtime.rs) checks interrupt delivery between
  blocks inside WHP. External, software and timer interrupts have priority
  in that order. A timer interrupt sets `scause` to `0x8000000000000005`.
- With `run-s`, normal shutdown or reboot must occur within 100,000 blocks by default.
  `--stop-after-timer` instead permits 100 million blocks and 16 MiB of
  console output. The timer handler must set a future deadline or disarm
  the timer via SBI TIME and execute its matching `SRET`. Early reset,
  unhandled trap or budget exhaustion fails the check. Timer runs save
  `serial.log` and `status.txt` under `target/misa-rv64-sbi/<backend>/`.
- Shadow is the default. `--backend all` compares the stop reason, console
  bytes, registers, CSRs, device state, virtual time, interrupt counts,
  timer evidence, non-identity Sv39 fetch flag and all 128 MiB of RAM.

#### Check the same ELF on QEMU

```powershell
.\tests\rv64-sbi\check.ps1
```

The [reference check](tests/rv64-sbi/check.ps1) uses Docker Buildx
directly or through the default WSL2 distribution. The first build needs
network access. The [pinned image](tests/rv64-sbi/Dockerfile) runs
QEMU 10.0.13 with OpenSBI 1.6 on a single-hart 128 MiB `virt` machine.
The check verifies the ELF digest, both guest messages in order and
shutdown within 30 seconds. Find the firmware banner, tool versions,
ELF digest and serial output in `target/misa-rv64-sbi/qemu.log`.
QEMU supplies its own device tree and clock. Exact tick counts are
compared only across Misa backends. Ordinary Misa builds and tests
run independently of this reference check.

### ARM example

```powershell
cargo run --locked --release -- run-s tests/fixtures/arm-supervisor.elf --backend all
```

Expect `result = 0x0000002b` on shadow and TLB256. The
[ARM fixture](tests/fixtures/arm-supervisor.S) enters User mode at
`0x40000000`. It reads 1 from the first 1 KiB of a page. Reading the next
quarter raises a data abort. The handler verifies the address, domain,
fault status and return address, repairs the permissions and retries the
load. The user program now reads 40, adds 1 and calls the supervisor.

The supervisor maps different code at the same virtual PC. It adds 1 again
to reach 42. Finally, the supervisor patches a function through a writable
alias, invalidates the instruction cache and calls it again to obtain 43.
Both calls run in SVC mode without an intervening exception.

### ARM supervisor guest contract

The reference CPU is the [ARM926EJ-S](https://documentation-service.arm.com/static/5e8e3d1088295d1e18d3a9b2).
The supervisor profile adds synchronous exceptions and an MMU to the
[ARM and Thumb instruction subset](#arm-guest-contract).

- Use static little-endian ARM ELF32 EABI5. Link each nonempty `PT_LOAD`
  with equal virtual and physical addresses in the low 4 MiB. Disjoint
  segments can share a page and RWX is allowed. The entry must be a
  word-aligned ARM instruction in executable file data.
- Start in ARM state with `CPSR = 0xd3` (SVC, IRQ and FIQ masked), low
  vectors and the MMU off. Registers other than PC, register banks and RAM
  start at zero before segment data is copied. The guest supplies its
  stacks, exception vectors and page tables. All RAM is initially RWX.
- Only SVC mode can report `r0` through `SVC #0` with `r7 = 0x4d495341`.
  Every other service call enters the SVC vector, including a matching call
  from User mode. The 100,000-block limit includes failed instruction fetches.
- The [CPU model](src/arm_system.rs) implements User, System, SVC, Abort,
  Undefined, IRQ and FIQ banks. ARM-state `MRS` and `MSR` access CPSR and
  the current exception mode's SPSR. User writes affect NZCVQ only.
  `LDM` with PC and the `^` suffix restores CPSR from SPSR after loading
  the registers. Without PC, `LDM^` and `STM^` transfer the User bank
  without writeback. `LDRT`, `LDRBT`, `STRT` and `STRBT` check user
  permissions even if a privileged mapping is cached. Board devices
  and IRQ delivery are specific to
  [ARM Linux](#arm-linux-platform). FIQ delivery and Jazelle are unsupported.

Handlers enter ARM state with IRQ masked. They save the previous CPSR in
SPSR and return with the saved flags, mode and instruction set. Vector
offsets are relative to zero or `0xffff0000` according to CP15 c1.V.

| Exception | Offset | Saved LR | Typical return |
| --- | --- | --- | --- |
| Unsupported instruction or illegal CP15 access | `0x04` | Next instruction | `MOVS pc,lr` |
| Service call | `0x08` | Next instruction | `MOVS pc,lr` |
| Prefetch abort | `0x0c` | Faulting PC + 4 | `SUBS pc,lr,#4` |
| Data abort | `0x10` | Faulting PC + 8 | `SUBS pc,lr,#8` |

Word alignment checks stay enabled, even with the MMU off. The
[base-restored abort model](https://documentation-service.arm.com/static/5f8dacc8f86e16515cdb865a#page=61)
preserves the original base register if a multi-register transfer aborts.
Other completed transfers remain visible. A split Thumb call faults at
its first halfword and leaves the caller's LR unchanged.

#### ARM address translation and maintenance

Use ARM-state `MRC` and `MCR` with p15, `opc1 = 0` and r0–r14.
Unsupported operations enter the Undefined vector.

| CP15 register | Supported operation |
| --- | --- |
| c0 | Read CPU ID `0x41069265` and cache type `0x01dd20d2` |
| c1 | Control MMU enable, S/R protection and high vectors. I and C read back their written values. A stays set |
| c2, c3 | Set the 16 KiB-aligned translation table base and domain access control |
| c5, c6 | Read/write data and instruction fault status (c5, `opc2 = 0` or `1`) and data fault address (c6). Prefetch aborts leave c6 unchanged |
| c7 | Invalidate instructions with `c7,c5,0` or `c7,c5,1`, invalidate both caches with `c7,c7,0`, wait for interrupt with `c7,c0,4`, drain writes with `c7,c10,4`. Data cache maintenance completes immediately on coherent RAM. Test-and-clean reads to NZCV set Z |
| c8 | Invalidate the TLB with CRm c5, c6 or c7 and `opc2 = 0` (all) or `1` (by address) |

The [walker](src/arm_system/mmu.rs) supports 1 MiB sections, coarse and
fine tables, 64 KiB large pages, 4 KiB small pages and fine-table 1 KiB
tiny pages. Client domains check AP bits, including 16 KiB and 1 KiB
subpages. Manager domains bypass AP checks. Instruction fetch uses read
permission. Out-of-RAM table walks and physical accesses raise external aborts.

Invalidate the TLB after changing descriptors, including when reusing
the same TTBR for a new address space. Invalidate the instruction cache
after patching code. Address-specific maintenance conservatively covers
all entries. The [partition runtime](src/runtime/arm.rs) clears L1 code
on exceptions, returns, mode changes and translation-context writes.
Physical cache timing, write buffering and FCSE are unmodeled.

For ARM supervisor and Linux guests, `--backend shadow` keeps up to eight
[x64 page-table roots](src/arm_system/shadow.rs) keyed by TTBR and User
versus privileged access. Exceptions, returns, mode changes and c2 writes
select the matching root. Switching roots reloads CR3 without PCID.
Writes to c1 or c3 and all c8 maintenance clear data mappings across
every root. The software TLB also clears on every context switch.

Roots share an 8 MiB pool of leaf tables. The least recently used root
is recycled when all eight slots are occupied. If the pool fills, Misa
clears all roots before allocating another table. Boots and restores
always start empty. Two adjacent ARM 1 MiB sections can share a single
non-executable 2 MiB x64 data mapping when the virtual and physical spans
are aligned, contiguous, entirely in RAM and equally accessible in the
current mode. A later TLB invalidation discards the whole mapping.

Both backends cache a 4 KiB mapping only when its four quarters map
consecutively into one aligned physical page with identical effective
permissions. Otherwise each access is checked separately. Instruction
blocks end at 1 KiB boundaries, with a separate check for a Thumb call
suffix. CP15 operations, refills and exception delivery run inside WHP.

## Rebuild the examples

All seventeen ELFs are included for normal builds and tests.
The [RV32 build script](tests/fixtures/build.ps1) uses Rust's bundled
assembler and linker. It enables M, A, Zicsr and Zifencei for both supervisor
examples. To regenerate the three RV32 binaries with Rust 1.100.1, run
these commands from the repository root.

```powershell
rustup target add riscv32i-unknown-none-elf
.\tests\fixtures\build.ps1
```

To regenerate all six RV64 ELFs with Rust 1.100.1, install the IMAC and
GC targets. The [build script](tests/fixtures/build-rv64.ps1) disables
linker relaxation for all six. It uses IMAC for the checksum with
atomics disabled and for the atomics example with and without compressed
instructions. The floating-point and supervisor examples use the GC
target's LP64D ABI. The default RISC-V supervisors share a
[linker script](tests/fixtures/supervisor.ld). The [RV64 SBI script](tests/fixtures/rv64-sbi.ld)
places the entry at the first load address for direct boot on QEMU.

```powershell
rustup target add riscv64imac-unknown-none-elf riscv64gc-unknown-none-elf
.\tests\fixtures\build-rv64.ps1
```

To regenerate the ARM checksum, both interworking ELFs, the DSP example,
the supervisor ELF and the three register experiment ELFs with Rust 1.100.1,
run these commands from the repository root.

```powershell
rustup target add armv5te-unknown-linux-gnueabi
.\tests\fixtures\build-arm.ps1
```

The [ARM build script](tests/fixtures/build-arm.ps1) uses the target's
`core` library and Rust's bundled `rust-lld`. The three register workloads share
the [checksum layout](tests/fixtures/arm-checksum.ld). The
[supervisor](tests/fixtures/arm-supervisor.ld) has its own linker script.
The other examples use the [mixed-state layout](tests/fixtures/arm-mixed.ld).
The interworking example links twice
with different entry symbols. None of the ELFs require Linux startup code or libc.

## Run the demos

```powershell
cargo run --release
```

Each demo starts a fresh partition and checks its own result. To select one,
run `cargo run --release -- protect` or substitute another name from the table.

| Demo | Expected result |
| --- | --- |
| `sum` | Sum 8 down to 1 in guest RAM. Verify 36 and the accessed and dirty bits. |
| `protect` | Try to write through a read-only alias. The RV32 handler reads the saved PC, cause and address. Memory stays unchanged. |
| `remap` | Change a guest PTE and execute `SFENCE.VMA x0, x0`. Reading the same virtual address returns 0 before the change and 42 afterward. |

The default backend is `shadow`. Select `tlb64`, `tlb256` or `tlb1024` for a
direct-mapped software TLB. Selecting `all` compares guest registers, PC,
trap state and all 4 MiB of RAM, including guest page tables.

```powershell
cargo run --release -- sum --backend tlb256
cargo run --release -- all --backend all
```

The output counts executed and translated blocks, emitted bytes, successful
data refills, local x64 page faults, global invalidations and returns from
`WHvRunVirtualProcessor`. A denied access can cause a local fault without a
successful refill. WHP returns count transitions back to the Windows
application. Internal hypervisor transitions are invisible to this counter.

## Reproduce the comparison

```powershell
cargo run --release -- bench
```

The full run uses 213 cases, five variants, one discarded warm-up round
and 11 measured rounds. The benchmark adds `shadow_full`, which clears all
8 MiB without tracking refills. The demos and ELF runner still offer four
backends. Each trial starts a fresh partition. The benchmark records startup
and translation separately, primes the backing pages, then times cached guest
code and checks guest results and counters after each phase. Windows PowerShell
reads CPU and OS metadata from the local registry once before measurement.

The 199 [original cases](benchmarks/v0.1.1/report.md) cover sequential and
shuffled page traversals, first writes, remaps and controls. Two additional
sweeps touch one virtual page in each of 1 to 2,048 shadow leaf tables.
`populated_fence` prepares mappings outside the timer and times one fence.
`refill_fence` includes the guest loads and repeats the cycle 16 times.
Both report nanoseconds per fence, including a share of the WHP return.

Find `host.json`, `samples.csv`, `summary.csv` and `comparison.md` under
`target/misa-bench/`. The comparison shows crossover intervals and fence
timings. The summary includes paired differences against each alternative
and the clear, fence, countdown and empty-return controls.
Use `cargo run --release -- bench --quick` for a 30-case, three-round smoke
run in `target/misa-bench/quick/`. See the [reference report](benchmarks/v0.1.3/report.md)
for timing boundaries, units, noise handling and interpretation.

## Measure Sv39 paging

```powershell
cargo run --locked --release -- bench rv64 --quick
cargo run --locked --release -- bench rv64
```

The [RV64 benchmark](src/rv64/bench.rs) runs generated supervisor images
in fresh WHP partitions. It compares `shadow`, `shadow-2m`, `tlb64`,
`tlb256` and `tlb1024`. Only this comparison enables `shadow-2m`. It can
map a complete, aligned 2 MiB span of guest RAM covered by a 2 MiB or
1 GiB Sv39 leaf. Bare accesses and 4 KiB leaves keep 4 KiB mappings.
The [ELF runners](#rv64-supervisor-address-translation) retain the four
public backends and their existing defaults.

The [workloads](src/rv64/bench/workload.rs) traverse low user and high
supervisor addresses, measure first writes and test sparse allocation
through pool exhaustion. Cold and warm data probes run cached code with
one WHP return. A separate test times a single `satp` write through the
block-budget exit. Repeated switches include subsequent fetches and host
retranslation. Controls read or rewrite the current root or execute
`SFENCE.VMA`.

The full run rotates the five variants over 51 cases, one checked warm-up
and 11 measured rounds. Quick mode uses 26 cases and three measured rounds.
Find `host.json`, `samples.csv`, `summary.csv` and `comparison.md` in
`target/misa-bench/rv64/` or its `quick/` subdirectory. The
[reference report](benchmarks/v0.9.5/report.md) explains the timing
boundaries, shared physical frames and paired results.

## Compare ARMv5TE register mappings

```powershell
cargo run --locked --release -- bench arm --quick
cargo run --locked --release -- bench arm
```

Misa runs [built-in ARM-state traces](src/arm/traces.rs) in WHP on shadow
paging and the 256-entry software TLB. The legacy control uses the RV32
register convention. The [experimental x64 ABI](src/execution.rs) uses
a 64-bit dispatch key and a context with helper addresses. Compare its
memory-backed variant with plans that keep r0–r3, r0–r5 or r0–r7 in x64
registers across cached blocks. The RV32 runners retain their existing ABI.

The full comparison uses 11 measured rounds of 65,536 loop iterations.
The quick check uses three rounds of 4,096 iterations. Each case checks
registers, PC, NZCVQ, exits, block counts, refills and all 4 MiB of RAM
against an [independent interpreter](src/arm/reference.rs). Find
`samples.csv`, `summary.csv` and `host.json` in `target/misa-bench/arm/`
or its `quick/` subdirectory. The [report](benchmarks/arm-registers/report.md)
explains the timing boundaries and how spill counts are derived.

The benchmark pretranslates immutable trace words and uses separate flat
data RAM. The [ARM ELF runner](#run-an-arm-program) shares the instruction
emitter and checks the loaded image's page permissions on demand.

### Profile-guided ARM register selection

```powershell
cargo run --locked --release -- bench arm --profile-guided --quick
cargo run --locked --release -- bench arm --profile-guided
```

The [benchmark](src/arm/measure/guided.rs) first interprets a Rust
[statistics loop](tests/fixtures/arm-reg-train.rs). It ranks r0–r14 by
executed reads plus writes, breaking ties by lower register number.
It freezes the ranking before running any evaluation workload.
`guided4`, `guided6` and `guided8` bind the first four, six and eight
registers in that order on both backends. Normal ELF and Linux runs
keep memory-backed registers.

All ten traces use the five original controls and the three guided plans.
The [integer filters](tests/fixtures/arm-reg-filter.rs) and
[strided memory updates](tests/fixtures/arm-reg-stride.rs) use the four
controls compatible with mapped ELFs and the same guided plans.
Both Rust programs run 32,768 iterations. The cold ELF time includes
on-demand translation. The warm run restores the initial registers and RAM
and must finish without any new translations. Both runs check the result,
CPU state, block count, fault and refill counters and all 4 MiB of RAM.

One warm-up precedes 11 measured rounds, or three with `--quick`.
Find `training.csv`, `samples.csv`, `summary.csv` and `host.json` in
`target/misa-bench/arm/profile-guided/` or its `quick/` subdirectory.
The [report](benchmarks/v0.7.2/report.md) compares each guided plan
with memory-backed registers and the fixed plan of the same size.

## How the prototype works

The [machine configuration](src/abi.rs) selects physical RAM and services.
The [Linux loader](src/linux.rs) validates a raw kernel and supplies boot
arguments. The [ELF loader](src/elf.rs) checks physical segments and the
entry point. Both prepare a [boot image](src/rv32.rs) before the
[RV32 machine](src/rv32/system.rs) creates a fresh WHP partition.

The machine handles translations, SBI and device accesses. It reports
console output, timer changes, budget exhaustion and reset requests to
the caller. Only the [Linux session](src/linux/boot.rs) requires kernel
boot milestones, shell prompts and filesystem checks. Both RV32 and ARM
use the same [console queues](src/devices.rs) and [virtio block device](src/devices/block.rs).
Each board routes its own interrupts.

The RV32 execution path works as follows.

1. The [host](src/machine.rs) sets up one x64 virtual processor in long mode.
   The low 4 GiB of its linear address space are reserved for RV32 virtual
   addresses. A separate mapping above 4 GiB gives the runtime access to the
   state, stack, code cache, page tables and guest RAM.
2. The [dispatcher](src/runtime.rs) checks a 4,096-entry direct-mapped
   table tagged with full guest PCs. A hit jumps straight to cached code.
   The SBI machine checks a [second level](#linux-translation-cache) on a miss.
   If neither level can supply a block, the host checks fetch permissions
   and [translates](src/jit.rs) up to 64 instructions within one page.
   Control transfers end the block.
3. Shadow loads and stores use x64 address-size overrides. On a missing
   shadow mapping, the partition's vector 14 handler calls the shared
   [Sv32 walker](src/sv32.rs), marks the corresponding shadow leaf table,
   installs a 4 KiB mapping and retries the instruction with `IRETQ`.
   A writable guest page with a clear dirty bit is initially mapped
   read-only after a load.
4. For software TLBs the JIT emits a size-specific index and tag check.
   A hit adds the entry's address bias to the guest address. A miss calls
   the same walker inside the partition. A separate write tag forces the
   first store to a clean mapping through the walker to set the dirty bit.
5. Fetch faults, denied data accesses and instruction exceptions use the
   same [trap logic](src/guest.rs). For supervisor guests, privilege changes,
   `satp` writes and every form of `SFENCE.VMA` invalidate all data mappings
   and first-level entries. Changes to SUM or MXR clear just the data mappings.
   `FENCE.I` clears just the first-level entries. Each of these operations
   ends the block so the next instruction sees the updated context.
   The reported code cache flush count tracks capacity evictions.

### Linux translation cache

After a first-level (L1) miss, the RV32 runtime probes a 65,536-entry table
(L2) indexed by a hash of the guest PC. A matching PC identifies a
candidate. The runtime performs a fresh instruction fetch through the
Sv32 walker, including execute and privilege checks and the accessed-bit
update. It then compares every instruction in the block with the saved
words. If they match, it restores the L1 entry and executes the block
without leaving WHP. A denied fetch returns to the host for normal trap
delivery. Changed code goes back through the translator.

This check allows L2 entries to survive address-space changes and fences.
The virtual PC and instruction words determine the generated code for a
fixed backend and execution profile, even when the physical page changes.
An L2 hit advances virtual time and consumes the same budget as an L1 hit.

The [partition](src/whp.rs) maps the 1 MiB index and 1 MiB instruction
snapshots read-only, and 6 MiB of x64 code read-only and executable.
The host clears both levels before recycling either storage area.
The classic benchmark control, demos, fixed-mapping ELFs, bare supervisor
ELFs and single-step tests use the original single-level dispatcher and
1 MiB of code storage.

## Scope

RV32 guests support RV32IMA and `FENCE.I`. Misaligned instruction targets,
halfwords and words trap. The JIT emits native multiply and divide sequences.
The partition runtime executes LR/SC and all nine word AMOs through the
guest page walker. One reservation covers an aligned physical word. A new
LR replaces it. SC, other committed stores, AMOs, traps, `SRET` and `satp`
writes clear it. Even a failed SC checks write permission and sets A/D on
a permitted Sv32 translation. With one hart and ordinary RAM, `FENCE` and the
atomic acquire/release bits need no additional synchronization.

The [demos](src/demo.rs) and RV32 microbenchmarks additionally support three CSR reads,
global `SFENCE.VMA` and a terminating `EBREAK`. Their code stays immutable,
so these fences only clear data mappings. With shadow paging a two-level
bitmap tracks which of the 2,048 leaf tables received mappings. A global
fence clears each marked 4 KiB table once and always reloads CR3, even when
the bitmap is empty. Software backends clear their active TLB entries.
Demos and external programs default to a 100,000-block limit. Each failed fetch
also consumes one block, bounding faults in the handler itself. Benchmarks
derive a checked block budget from their loop counts.

The RV32 SBI machine provides the supervisor clock, timer and SBI services.
RV32 Linux disk boots also attach the PLIC and virtio disk. RV32 guests
do not support compressed instructions, M-mode, networking, multiple
disks or multiple harts.

## Tests

```powershell
cargo test
cargo test --release -- --include-ignored
cargo clippy --all-targets -- -D warnings
cargo fmt --all -- --check
```

To test F12, a failed save and retry, independent restores and a reboot
across processes, build the Linux images and run `.\linux\checkpoint.ps1`
and `.\linux\checkpoint.ps1 -Arch arm`. Each script drives its own hidden
Windows console with a fresh working directory under `target/misa-linux/`.

`cargo test` runs host-side tests, including all three RV32 ELFs in an
[independent Rust interpreter](src/reference.rs) with its own Sv32 walker,
all six RV64 ELFs in the [RV64 interpreter](src/rv64/reference.rs)
and all eight ARM ELFs in the [ARM interpreter](src/arm/reference.rs).
The release run with ignored tests also creates WHP partitions.
[Differential tests](src/reference/whp.rs) compare the JIT with the
interpreter after each instruction on all four backends and the full-clear
benchmark baseline. Each step checks guest state and all RAM, including
page table updates. A mismatch identifies the backend, guest PC, instruction
and differing value. The tests repeat the programs with normal blocks,
compare final RAM and registers, and exercise dispatch collisions, cache
eviction, traps, selective invalidation and the demo and benchmark counters.
The [SBI dispatcher tests](src/reference/whp/linux.rs) also exercise
cache hits across remaps and fences, execute permission changes, patches
to the final word of a block, MMIO and timer delivery. The [SBI supervisor
tests](src/rv32/supervisor.rs) compare two successive boots on shadow
and TLB256, including all RAM, console bytes and virtual time.

The [RV64 differential tests](src/rv64/tests/whp.rs) compare single-step
and cached execution with an [independent interpreter and Sv39 walker](src/rv64/reference.rs)
on all four backends. They exercise both canonical halves, guest addresses
equal to runtime addresses, noncanonical aliases of warm entries, dirty
bit updates, sparse pool exhaustion, PC collisions and arithmetic limits.
The [atomic tests](src/rv64/tests/whp/atomics.rs) also check reservation
state, physical aliases, failed SC permissions and each AMO at both widths.
A synthetic writable alias patches a cached instruction before `FENCE.I`.
The tests replace one word with another word or two compressed instructions
and check that the new code executes without a second data refill.
The [compressed interpreter](src/rv64/reference/compressed.rs) independently
checks all 65,536 halfword patterns against the decoder. The [RV64C WHP
tests](src/rv64/tests/whp/compressed.rs) cover halfword targets, split
fetches and reservation clearing.
The [floating-point interpreter](src/rv64/reference/float.rs) uses a
separate arithmetic implementation, `era2m_softfloat`, with its RISC-V
policy. [Host tests](src/rv64/tests/float.rs) compare raw results and
flags across all rounding modes. [WHP tests](src/rv64/tests/whp/float.rs)
also cover changes to `frm` on a cache hit, precise faults, NaN boxing
and reservation clearing on compressed and full-width stores.
The [RV64 supervisor tests](src/rv64/tests/whp/supervisor.rs) compare
privilege and CSR changes with the [independent supervisor interpreter](src/rv64/reference/supervisor.rs).
They cover nested traps, split-fetch repair, address-space switches,
permission revocation, FP state transitions and sparse shadow reset.
Cached execution checks for exactly one WHP return per translation
plus the terminal return.
The supervisor tests also exercise the experimental large-page policy.
The [Sv39 benchmark tests](src/rv64/bench.rs) run every workload in the
interpreter and compare selected WHP executions at the TLB and shadow
pool boundaries, on first writes and across real root changes.
The [RV64 SBI tests](src/rv64/tests/whp/board.rs) check single-instruction
execution against the interpreter and repeat cached boots in fresh
partitions. They also cover rearming from a U-mode loop, high physical
addresses, inaccessible vectors, reset outcomes and budget exhaustion.
Device tests exercise signed and unsigned UART loads, compressed PLIC
transfers, RAM-to-MMIO remapping, self-IPIs, interrupt priority and
timer stops with missing service or return. Tests also cover simultaneous
disk and UART interrupts, input waking `WFI`, DMA bounds above the RAM
base and shell responses split across serial writes. The [reuse tests](src/rv64/tests/whp/reuse.rs)
check L1 collisions, timer delivery, fences, modified instructions, remapping,
privilege changes and faults on split fetches. The [NetBSD checks](#boot-netbsd)
run separately from Cargo tests.

The [ARM differential tests](src/arm/program/tests.rs) cover shadow and
TLB256 with memory-backed registers and with r0–r7 pinned. They compare
each instruction and the final cached execution with the interpreter,
including both instruction sets at one address, calls spanning pages,
failed predicates and writes to code. The [multiple-transfer cases](src/arm/program/tests/multiple.rs)
check base overlap, writeback and partial faults. The [DSP cases](src/arm/program/tests/dsp.rs)
check saturation, signed products, accumulation overflow and Q across
refills, instruction-set switches and cached loops.
Separate tests force dispatch collisions and code-cache eviction.
The [profile tests](src/arm/measure/guided/tests.rs) check the training
ranking, noncontiguous bindings, paired comparisons, register preservation
on exits and warm ELF execution.

The [ARM supervisor tests](src/arm/program/tests/supervisor.rs) compare
banked registers, saved status, CP15 state and RAM with an
[independent interpreter and page walker](src/arm/reference/supervisor.rs).
They exercise permission revocation, discontiguous tiny pages, nested
exceptions, Thumb retries, high vectors and failed handler fetches.
Cached runs check that each WHP return corresponds to a translation
request or the final result.
The [shadow paging tests](src/arm/program/tests/supervisor/roots.rs)
exercise permission changes in inactive roots, writable aliases,
large-page boundaries, least-recently-used replacement and exhaustion of
the shared leaf pool. The [Linux tests](src/arm/program/linux/tests.rs)
also check that a restored CPU starts with empty roots in its saved mode.

The [ARM integer cases](src/arm/program/tests/integer.rs) cover carry,
register shift boundaries, multiplication, signed loads, scaled offsets
and PC writes. The [ARM Linux tests](src/arm/program/linux/tests.rs)
exercise translated device accesses, IRQ masking, delivery inside cached
loops, bank restoration, rearming, simultaneous timer and UART events,
FIFO backpressure, idle wakeup and poweroff. The cache tests cover
both instruction sets at one PC, discontiguous Thumb calls, remaps,
permission changes, instruction patches and eviction on both layouts.
They also exercise four colliding keys, FIFO replacement, full code
and snapshot arenas and the first fetch in a fresh partition.
The [reboot tests](src/arm/program/linux/tests/reboot.rs) check retained
entries against fresh mappings, reject incompatible translation settings
and verify that refilling and recycling the local cache leave the retained
bytes unchanged.
