# Misa roadmap

The [next milestones](#planned-milestones) bring up non-Linux guests
on a shared RISC-V machine running inside Windows Hypervisor Platform (WHP).
The [RV32 SBI machine](README.md#rv32-sbi-machine) runs Linux and a
standalone supervisor. The [RV64 SBI machine](README.md#rv64-sbi-machine)
boots [NetBSD 11.1](README.md#boot-netbsd) into a persistent single-user shell
and runs a standalone supervisor. Both ELFs also boot on QEMU with OpenSBI.
The [v0.10.4 comparison](benchmarks/v0.10.4/report.md) separates the
effects of x64 code capacity and translated block reuse inside WHP.
The [v0.10.3 comparison](benchmarks/v0.10.3/report.md) measures NetBSD
boot and the same shuffled 8 MiB memory workload used on RV32 Linux.

Misa boots [RV32 Linux](README.md#boot-linux) and [ARM Linux](README.md#boot-arm-linux)
from separate writable ext2 disks. Both support guest reboot and a
disposable RAM-only BusyBox shell.
It runs [freestanding ARM and Thumb programs](README.md#run-an-arm-program)
and [ARM supervisors](README.md#arm-supervisor-guest-contract).
The [RV64GC runner](README.md#run-an-rv64-program) runs static ELF64
programs with fixed Sv39 mappings, mixed 16-bit and 32-bit instructions,
atomics, `FENCE.I`, single and double precision and floating-point CSRs
on all four RISC-V backends.
The [RV64 supervisor](README.md#rv64-example) starts in Bare mode,
builds its own Sv39 page tables, runs two user programs and repairs a
page fault inside WHP.
The [v0.9.5 comparison](benchmarks/v0.9.5/report.md) measures sparse
Sv39 shadow paging, a 2 MiB prototype and three software TLBs.
The [v0.8.4 results](benchmarks/v0.8.4/report.md) compare retaining
ARM shadow address spaces with and without 2 MiB pages.
The [v0.8.3 comparison](benchmarks/v0.8.3/report.md) measures capture and
restore at two points in each Linux disk workload. Both architectures
support [saving and resuming a shell](README.md#save-and-resume-linux).
The [v0.8.2 experiment](benchmarks/v0.8.2/report.md) measures how much
ARM Linux can reuse from a previous boot in a fresh WHP partition.
The [v0.8.1 comparison](benchmarks/v0.8.1/report.md) measures WHP
execution costs and the overhead of collecting counters on both guests.
The [v0.7.0 checks](#v070--boot-a-persistent-arm-linux-system-complete)
verified ARM file persistence across reboots and backend changes.
The [v0.7.2 experiment](benchmarks/v0.7.2/report.md) compares fixed and
profile-guided register mappings on ARM traces and compiled Rust programs.
The [v0.7.1 measurements](benchmarks/v0.7.1/report.md) compare complete
ARM disk sessions with direct-mapped and four-way translation caches.
The [ARM RAM measurements](benchmarks/v0.6.3/report.md) compare time to the
BusyBox prompt and time to run shell commands with and without block reuse.
The [RV32 measurements](benchmarks/v0.4.1/report.md) compare Linux boot,
memory access and disk I/O with and without translated block reuse on
shadow paging and three software TLB sizes.

## v0.1.0 — Working baseline

The [three demos](src/demo.rs) exercise cached dispatch, Sv32 fault handling
and remapping inside a WHP partition. They use a fixed instruction page, 4 MiB
of guest RAM and a terminal trap handler. Keep all three as regression tests.

## v0.1.1 — Shadow paging and software TLBs (complete)

The three demos agree on architectural state and guest RAM across shadow
paging and direct-mapped software TLBs with 64, 256 and 1,024 entries.
All four use the same [Sv32 walker](src/sv32.rs) and block dispatcher.

The [original comparison](benchmarks/v0.1.1/report.md) used a full shadow clear.
On the reference host, shadow paging won many long, stable traversals.
All three software TLBs won every tested remap interval. Clearing the 8 MiB
shadow table alone took about 0.88 ms per warm iteration.

## v0.1.2 — Run external RV32I programs (complete)

The [ELF loader](src/elf.rs) maps static RV32I programs, sets up a guarded
stack and accepts a 32-bit result through `ECALL`. The translator handles
the full base integer instruction set with precise exceptions. A bounded
dispatch table and code cache support multiple immutable executable pages.

Run `cargo run --release -- run tests/fixtures/checksum.elf --backend all`.
The [Rust fixture](tests/fixtures/checksum.rs) calls a function on a second
page, returns and reports `0x6b5ad6ad` on each backend.

The [differential tests](src/reference/whp.rs) check registers, memory and
traps against a test-only Rust interpreter, then repeat the programs with
normal cached blocks. See the [guest contract](README.md#guest-contract)
and [test commands](README.md#tests).

## v0.1.3 — Selective shadow clearing (complete)

The runtime tracks populated shadow leaf tables on successful refills.
A global fence clears only those tables, resets the bitmap and reloads CR3.
The original full clear remains available as a benchmark control.

Run `cargo run --release -- bench` to reproduce the
[comparison](benchmarks/v0.1.3/report.md). On the reference host, one load
per remap took 0.94 µs with selective clearing and 889.03 µs with the full
clear. All three software TLBs won through 256 loads per remap. Selective
shadow won at 4,096 loads and every longer interval tested.

## v0.2.0 — RV32IMA and supervisor execution (complete)

Both ELF runners support multiply, divide, LR/SC, word AMOs and
[`FENCE.I`](https://docs.riscv.org/reference/isa/unpriv/zifencei.html).
The [supervisor runner](README.md#run-a-supervisor-program) starts one
hart in Bare S-mode. The guest controls [Sv32 permissions](https://docs.riscv.org/reference/isa/priv/supervisor.html),
trap delivery, `SRET` and address-space switches.

Run `cargo run --release -- run-s tests/fixtures/supervisor.elf --backend all`.
The [fixture](tests/fixtures/supervisor.S) reuses one user PC in two address
spaces, repairs a page fault, retries the load and patches cached code.
Each backend reports `0x0000002b`. The [supervisor tests](src/reference/whp/supervisor.rs)
also check executable remapping, permission revocation and nested traps
against a Rust interpreter with an independent page walker.

## v0.3.0 — Reach the Linux console (complete)

The [Linux runner](README.md#boot-linux) enters Linux 6.12.123 directly
in S-mode. A generated device tree describes a single RV32IMA hart, Sv32,
configurable RAM and a 10 MHz virtual timebase. Misa implements SBI BASE,
TIME and DBCN for the early console and timer.

With the v0.3.0 image, all four public backends
printed the banner and reached timer initialization at PC `0xc0148164`
with 128 MiB. The [timer tests](src/reference/whp/linux.rs) also check
cached-loop delivery, rearming, masking and privilege transitions. Each boot
preserves the console log and final CPU diagnostics under `target/misa-linux/`.

## v0.3.1 — Reach an interactive shell (complete)

The [image build](linux/build.ps1) embeds a static RV32IMA BusyBox
[initramfs](linux/initramfs.list). [`/init`](linux/init) sets up the guest
filesystems and starts BusyBox init as PID 1. Use [`--shell`](README.md#boot-linux)
to interact with ash over the SBI console. Use `exit` to power off.

The [smoke test](linux/smoke.ps1) boots each backend twice with 128 MiB.
Each session starts a child process, verifies a file's SHA-256 digest,
checks that `sleep 1` spans at least 10 million guest ticks and a timer
interrupt, then shuts down through SBI SRST. Rebuilding Linux and BusyBox
with the cached toolchains reproduced the same image byte for byte.

## v0.4.0 — Boot a persistent Linux system (complete)

The [Linux runner](README.md#boot-linux) boots a static RV32IMA ILP32
BusyBox system from a 32 MiB ext2 disk. A [virtio-mmio block device](src/devices/block.rs)
raises supervisor external interrupts through a [PLIC](src/rv32/plic.rs).
Guest `reboot` starts a fresh WHP partition with the same disk.
Use `--ram-only` for the disposable shell or `--timer` for the early boot check.

The [release checks](linux/smoke.ps1) verified eight distinct file digests
across guest reboots, two per backend. Each reboot also cleared the
temporary file in RAM. Rebuilding the kernel and pristine disk produced
byte-identical images.

The [Linux comparison](benchmarks/v0.4.0/report.md) covers 11 measured
rounds with 128 MiB. Shadow paging reached the shell in a median 7.30 s
and completed the shuffled 8 MiB workload in 62.1 ms. The three software
TLBs took 7.65–7.68 s and 83.7–83.9 ms on the same host. The report also
compares writing and syncing a 1 MiB file and reading it after reboot.

## v0.4.1 — Faster Linux boot (complete)

The [Linux dispatcher](src/runtime.rs) can recover a translated block inside
WHP after a first-level miss. It checks fetch permissions in the current
address space and compares every instruction with the saved words before
executing the block. The [second-level cache](README.md#linux-translation-cache)
uses 8 MiB outside guest RAM. Existing v0.4.0 images and disks work unchanged.

The [paired benchmark](benchmarks/v0.4.1/report.md) measured a 92.1–92.8%
reduction in median time to the BusyBox prompt across all four backends,
exceeding the 20% target. Shadow went from 7.38 s to 582 ms. All 192
boots passed, with matching guest state, block counts and device activity
between configurations.

## v0.5.0 — Independent experiment - ARMv5TE register mapping (complete)

Run `cargo run --locked --release -- bench arm` to compare two memory-backed
controls with four, six or eight pinned guest registers. The experimental
[x64 backend](src/execution.rs) accepts 32-bit and 64-bit state fields
and preserves bindings across dispatch. The [ARM frontend](src/arm.rs)
owns instruction semantics, PC behavior and NZCV.

The [report](benchmarks/arm-registers/report.md) compares generated code,
spills and execution time. All 2,200 measured batches matched the reference
interpreter. On shadow paging, four pinned registers reduced the dependent
r0/r1 loop from 18.27 to 6.42 ns per iteration. Moving the same arithmetic
to r4/r5 required the six-register plan to recover that gain. These results
cover built-in ARM-state traces on flat RAM.

## v0.5.1 — Run a freestanding ARM ELF (complete)

Run `cargo run --locked --release -- run tests/fixtures/arm-checksum.elf --backend all`.
The [runner](src/arm/program.rs) loads static, little-endian ARM ELF32
programs into 4 MiB of RAM with immutable code and a guarded stack.
It translates ARM-state blocks on demand and reports a result through
`SVC #0`. See the [guest contract](README.md#arm-guest-contract) for the
supported instructions and memory layout.

The [Rust fixture](tests/fixtures/arm-checksum.rs) returned `0x6b5ad6ad`
on shadow and TLB256. Each run executed 259 blocks with five translations
and six WHP returns. Rebuilding with Rust 1.100.1 produced a byte-identical
ELF. The [differential tests](src/arm/program/tests.rs) checked registers,
flags, PC, faults and RAM against the [interpreter](src/arm/reference.rs)
after each instruction and at the end of cached execution.

## v0.5.2 — ARM and Thumb interworking (complete)

Run the [mixed-state program](README.md#run-an-arm-program) from its ARM
or Thumb entry point. Both variants returned `0x0000002a` on shadow and
TLB256. The ARM entry executed 11 blocks with seven translations and the
Thumb entry executed 14 with ten translations. Both restored SP and r4.
Rebuilding all three ARM ELFs with Rust 1.100.1 reproduced identical bytes.

The [differential tests](src/arm/program/tests.rs) checked the JIT against
the interpreter after each instruction and after cached execution. They
covered both instruction sets at one address, calls split across pages,
skipped conditional stack operations and faults partway through a transfer.
The [guest contract](README.md#arm-guest-contract) lists supported forms
and explains which updates survive a fault.

## v0.5.3 — General multiple-register transfers and ARMv5TE DSP (complete)

The [runner](README.md#arm-guest-contract) supports all four ARM
`LDM`/`STM` addressing modes, Thumb `LDMIA`/`STMIA` and ARMv5TE signed
DSP arithmetic. Run `cargo run --locked --release -- run tests/fixtures/arm-dsp.elf --backend all`.
The [example](tests/fixtures/arm-dsp.S) copies two vectors in Thumb state
and computes their dot product in ARM state. The doubling step in `QDSUB`
sets the sticky Q flag. Both backends returned `0x8000002b` with SP
restored, three executed blocks, three translations and four WHP returns.
Rebuilding all four ARM ELFs with Rust 1.100.1 reproduced identical bytes.

The [transfer tests](src/arm/program/tests/multiple.rs) checked writeback,
base overlap, conditional execution and faults after partial transfers.
The [DSP tests](src/arm/program/tests/dsp.rs) checked signed products,
saturation, accumulation overflow and Q across cached blocks. Shadow and
TLB256 matched the interpreter with memory-backed registers and with
r0–r7 pinned. The [quick register comparison](README.md#compare-armv5te-register-mappings)
also verified all 300 measured trials.

## v0.6.0 — ARMv5TE supervisor execution (complete)

Run `cargo run --locked --release -- run-s tests/fixtures/arm-supervisor.elf --backend all`.
The [ARM supervisor](README.md#arm-supervisor-guest-contract) uses an
ARM926EJ-S profile with banked registers, synchronous exceptions and CP15.
The [page walker](src/arm_system/mmu.rs) supports sections and all three
page sizes. Both backends check individual accesses when a 4 KiB mapping
would cross a permission or physical mapping boundary.

The [fixture](tests/fixtures/arm-supervisor.S) repaired a user data abort,
retried the load, remapped executable code and patched a function through
a writable alias. Shadow and TLB256 each returned `0x0000002b` with 43
translated blocks and 44 WHP returns. The [partition runtime](src/runtime/arm.rs)
handled system instructions and exceptions without dedicated host exits.

The [supervisor tests](src/arm/program/tests/supervisor.rs) compared
single-step and cached execution with an [independent interpreter and
walker](src/arm/reference/supervisor.rs) using memory-backed registers and
r0–r7 pinned. All 150 release tests and 300 quick ARM benchmark trials
passed. Rebuilding the five ARM ELFs with Rust 1.100.1 reproduced identical bytes.

## v0.6.1 — Reach the ARM Linux console (complete)

Run `.\linux\build.ps1 -Arch arm` and `.\linux\smoke.ps1 -Arch arm`.
The [ARM Linux runner](README.md#boot-arm-linux) boots Linux 6.12.123
on a [Versatile/PB subset](src/arm_system/board.rs) with 128 MiB of RAM.
The [translator](src/arm/jit.rs) emits x64 directly for the new integer,
shift, multiply and transfer instructions. The partition handles CP15,
device accesses and IRQ delivery.

Two boots per backend produced identical serial logs. Each printed the
kernel banner, fetched `__mmap_switched` at virtual `0xc021d2e0` from
physical `0x0021d2e0` and took IRQ 4 at tick 1,043,114. Linux cleared
the SP804 at PC `0xc01799f0` in `sp804_timer_interrupt`. All four runs
completed 1,043,171 blocks and 4,934 device accesses with no synchronous
exceptions.

| Backend | Translations | WHP returns | Code cache flushes |
| --- | ---: | ---: | ---: |
| Shadow | 18,058 | 18,069 | 3 |
| TLB256 | 20,593 | 20,604 | 7 |

Rebuilding reproduced the same kernel, symbol map and configuration.
The [integer tests](src/arm/program/tests/integer.rs) compared single-step
and cached execution with the interpreter. The [platform tests](src/arm/program/linux/tests.rs)
checked uncached MMIO, masking, rearming and exception return.
All 159 release tests, 300 quick ARM benchmark trials, five ARM ELF
examples and the RV32 Linux smoke suite passed.

## v0.6.2 — Reach an interactive ARM Linux shell (complete)

Run `.\linux\build.ps1 -Arch arm`, then
`cargo run --locked --release -- linux target/misa-linux/arm/Image --arch arm --ram-only`.
The [ARM kernel](linux/arm.config) embeds a static ARMv5TE BusyBox and
starts ash on `ttyAMA0`. The [PL011](src/arm_system/board.rs) delivers
input on IRQ 12. Type `exit` or `poweroff` to shut down. Files live in RAM.

The [release checks](linux/smoke.ps1) ran two timer boots and two shell
sessions on each backend. The four shell transcripts matched byte for byte.
Each started ash as PID 22, ran a child as PID 23, verified the SHA-256
digest of `abc` and powered off through `0x100001fc`. With 32-bit time
syscalls enabled, `sleep 1` spanned 1,106,176 guest ticks and 111 timer
interrupts. Each session executed 6,181,597 blocks and skipped 2,940,917
idle ticks. Neither backend encountered an undefined instruction.

| Backend | Translations | WHP returns | Code cache flushes |
| --- | ---: | ---: | ---: |
| Shadow | 1,396,473 | 1,396,629 | 298 |
| TLB256 | 1,415,167 | 1,415,323 | 556 |

Rebuilding reproduced all seven artifact digests. The [supervisor tests](src/arm/program/tests/supervisor.rs)
checked User-bank transfers, unprivileged accesses and swaps against
the interpreter. The [platform tests](src/arm/program/linux/tests.rs)
covered FIFO backpressure, simultaneous interrupts, idle wakeup and
poweroff. All 169 release tests, 300 quick ARM benchmark trials, five
ARM ELF examples and the RV32 Linux smoke suite passed.

## v0.6.3 — Faster ARM Linux boot and shell (complete)

[ARM Linux](README.md#arm-linux-translation-cache) now recovers translated
blocks inside WHP after L1 misses. The runtime rechecks permission and
instruction bytes for the current ARM or Thumb PC. The cache uses 8 MiB
outside guest RAM. The v0.6.2 kernel and embedded BusyBox work unchanged.

The [paired comparison](benchmarks/v0.6.3/report.md) beat both 20% targets
on each backend over 11 measured rounds. Median times in milliseconds
cover boot to the prompt and the child-process and file-hash commands.

| Backend | Boot classic | Boot reuse | Reduction | Shell classic | Shell reuse | Reduction |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Shadow | 4,700.87 | 458.28 | 90.25% | 1,136.03 | 56.41 | 95.03% |
| TLB256 | 4,903.91 | 566.62 | 88.45% | 1,155.15 | 57.39 | 95.03% |

All 48 sessions matched guest state at both prompts and shutdown, with
byte-identical serial logs. The [cache tests](src/arm/program/linux/tests.rs)
covered collisions, eviction, remapping, denied fetches, instruction
patches, split Thumb calls and IRQ timing. All 179 release tests, 300
quick ARM benchmark trials, five ARM ELF examples and both Linux smoke
suites passed.

## v0.7.0 — Boot a persistent ARM Linux system (complete)

Rebuild with `.\linux\build.ps1 -Arch arm` for disk boots. The
[ARM shell](README.md#boot-arm-linux) uses 128 MiB of RAM and a writable
32 MiB ext2 disk. On first use, Misa copies the seed beside the kernel to
[`.misa/arm/rootfs.ext2`](README.md#arm-disk-and-recovery). Shadow and
TLB256 share this disk. Use `--ram-only` for a disposable shell.

The [runner](src/arm/program/linux.rs) holds the disk open exclusively
while `reboot` creates a fresh WHP partition, CPU, RAM, caches and devices.
The [virtio block device](src/devices/block.rs) shares its queue and
DMA checks with RV32 and signals IRQ 13 through the [ARM VIC](src/arm_system/board.rs).
The [platform tests](src/arm/program/linux/tests.rs) verified that an
uncached load and store each complete once in the same translated block,
preserving live registers and adding no ticks on resume.

Run `.\linux\smoke.ps1 -Arch arm` to repeat the [release checks](linux/smoke.ps1).
Each backend passed two timer boots, two RAM sessions and two disk reboot
pairs. Timer and RAM transcripts matched byte for byte within each mode.
Each pair used a private seed copy. All four saved files retained their
contents and SHA-256 digest across reboot, and `/tmp/misa-test` disappeared.
All eight disk boots reported `MISA root clean` and zero I/O errors.
The seed and managed disks stayed unchanged.

| Boot in each pair | Block IRQs | Reads | Writes | Bytes read | Bytes written |
| --- | ---: | ---: | ---: | ---: | ---: |
| Save and reboot | 44 | 21 | 27 | 308,224 | 118,784 |
| Verify and power off | 35 | 20 | 17 | 304,128 | 69,632 |

In a separate test, shadow saved `/root/greeting` and powered off.
A new TLB256 process reopened the managed disk without the seed and
verified that the file's SHA-256 digest matched.
Two rebuilds reproduced all eight artifact digests. All 186 release tests
including WHP, both Linux smoke suites and the quick
[ARM cache comparison](README.md#measure-arm-linux-block-reuse) passed.
The next milestone measured ARM disk sessions.

## v0.7.1 — Faster ARM Linux disk sessions (complete)

[ARM disk boots](README.md#arm-linux-translation-cache) use a four-way
translation cache with 32 MiB of storage outside guest RAM. Each reboot
starts with empty caches. RAM sessions and timer checks keep the 8 MiB
cache. Existing v0.7.0 kernels, seeds and managed disks work unchanged.

Run `.\linux\build.ps1 -Arch arm` to build the separate benchmark seed,
then `cargo run --locked --release -- linux target/misa-linux/arm/Image --arch arm --bench`.
The [paired comparison](benchmarks/v0.7.1/report.md) exceeded the 20%
target on each backend over 11 measured rounds. Median host wall times
include two boots, a synced 1 MiB write, reboot, readback, verification
and clean poweroff.

| Backend | v0.7.0 cache, ms | Four-way cache, ms | Reduction |
| --- | ---: | ---: | ---: |
| Shadow | 1698.54 | 1113.77 | 34.43% |
| TLB256 | 2042.70 | 1074.43 | 47.40% |

All 48 sessions matched their paired guest state and serial logs.
The optimized cache had eight index replacements and no capacity flushes
per session. Two ARM rebuilds reproduced all ten artifact digests.
All 191 release tests including WHP, both Linux smoke suites and the
quick ARM RAM and disk comparisons passed.

## v0.7.2 — Profile-guided ARM register selection (complete)

Run `cargo run --locked --release -- bench arm --profile-guided`.
The [benchmark](README.md#profile-guided-arm-register-selection) ranks
registers by reads and writes in one Rust statistics loop. It freezes
the mapping before evaluating ten traces and two other Rust ELFs on
shadow and TLB256.

The [paired report](benchmarks/v0.7.2/report.md) shows why one ranking
did not generalize. The four-register plan pinned r7, r5, r6 and r4.
It beat fixed4 in all 22 warm comparisons on the r4/r5 dependency chain
and lost all 22 on r0/r1. No guided plan cleared both the memory and
same-sized fixed comparisons on both compiled workloads and backends.
ARM ELF and Linux defaults remain memory-backed.

All 4,512 phases including warm-ups matched the interpreter. Two rebuilds
reproduced all eight ARM ELFs byte for byte. All 197 release tests
including WHP, both Linux smoke suites and both quick ARM register
comparisons passed.

## v0.8.0 — Share machine models across operating systems (complete)

Run `cargo run --locked --release -- run-s tests/fixtures/rv32-sbi.elf --machine rv32-sbi --backend all`.
The [supervisor](tests/fixtures/rv32-sbi.S) and diskless RV32 Linux use
the same [SBI machine](src/rv32/system.rs). The [configuration](src/abi.rs)
selects memory, services, interrupt routing and device windows. Each
loader supplies the entry point and [device tree](src/rv32.rs).
The [Linux session](src/linux/boot.rs) owns kernel and shell checks.
RV32 and ARM share [console queues](src/devices.rs) and the
[virtio block device](src/devices/block.rs).

All four RV32 backends executed 40 blocks, skipped 995 idle ticks and
requested a cold reboot at PC `0x4001010c`. Each fetched instructions
through a non-identity Sv32 mapping, printed both messages through DBCN
and handled one timer interrupt. The [reset test](src/rv32/supervisor.rs)
repeated the boot on shadow and TLB256 with fresh partitions. Registers,
RAM, console output and virtual time matched.

Two rebuilds reproduced the new ELF byte for byte. All 204 release tests
including WHP and both Linux smoke suites passed. The quick RV32
benchmark and both quick ARM register comparisons also passed.
The [quick Linux comparison](benchmarks/v0.8.0/report.md) covers RV32 boot, memory and file I/O,
the ARM RAM shell and ARM disk sessions against v0.7.2.

## v0.8.1 — Measure WHP execution costs (complete)

Use [`--bench --compare-whp-counters`](README.md#measure-whp-execution-costs)
to run the same workload with sampling off and on. Misa records
[host capabilities](https://learn.microsoft.com/en-us/virtualization/api/hypervisor-platform/funcs/whvgetcapability)
and reads [VP counters](https://learn.microsoft.com/en-us/virtualization/api/hypervisor-platform/funcs/whvgetvirtualprocessorcounters)
at phase boundaries. Each reboot starts a new counter baseline.

The [fault controls](src/machine.rs) show why the counts need separate
labels. On the reference host, `protect` delivered one RV32 store page
fault on shadow and TLB256. Shadow handled two local x64 faults and
TLB256 handled none. WHP reported zero ordinary page-fault events and
page-fault intercepts on both backends.

The [paired report](benchmarks/v0.8.1/report.md) covers 88 measured
pairs on RV32 disk, ARM RAM and ARM disk. Median counter reads cost
4.9–7.9 µs per phase and 36.6–37.7 µs per two-boot ARM disk session.
The middle half of paired wall-time differences included zero in 28
of 30 comparisons. Sampling remains opt-in.

All 212 release tests including WHP and both Linux smoke suites passed.
Paired logs and guest checkpoints matched across 336 boots including
warm-ups. All 72 disk pairs had byte-identical final disks.

## v0.8.2 — Reuse translations across guest reboots (complete)

Run the [ARM disk comparison](README.md#measure-arm-linux-reboot-reuse)
with `--arch arm --bench --compare-reboot-cache`. Both trials recreate the
partition, CPU, RAM, devices, L1 and data mappings. The warm trial keeps
the first boot's immutable 32 MiB L2 and adds a fresh 32 MiB cache.
The [runtime](src/runtime/arm.rs) checks current fetch permissions and
instruction bytes before restoring any L1 entry.

The [paired measurements](benchmarks/v0.8.2/report.md) exceeded the 20%
second-boot target on both backends over 11 rounds. Each warm boot reached
the prompt with six translations and 224 WHP returns, down from 30,848
translations and 31,066 returns.

| Backend | Cold second boot, ms | Warm second boot, ms | Reduction | Session reduction |
| --- | ---: | ---: | ---: | ---: |
| Shadow | 406.81 | 259.40 | 36.24% | 13.82% |
| TLB256 | 406.17 | 255.74 | 37.04% | 14.01% |

The read phase took longer in 21 of 22 pairs. Reuse across reboot
remains benchmark-only. All 96 boots including warm-ups passed, with
matching guest checkpoints, serial output and private disks within each
pair. All 221 release tests including WHP, both Linux smoke suites and
the quick benchmarks passed.

## v0.8.3 — Checkpoint and restore a running guest (complete)

Run `misa linux target/misa-linux/Image --save first.misa`, press F12
and continue with `misa linux --resume first.misa`. Both [Linux shells](README.md#save-and-resume-linux)
save the CPU, devices, pending input, virtual time, RAM, private disk and
original kernel. Each resume creates a fresh WHP partition and empty
translation caches. The managed disk stays unchanged.

The [paired comparison](benchmarks/v0.8.3/report.md) measured the first
prompt and the prompt after a synced 1 MiB write. Across all 12 guest,
backend and checkpoint combinations, median full capture took 51.02–78.77 ms.
Incremental capture took 2.28–5.15 ms. Median restore times were 50.35–53.35 ms
for full copies and 30.42–33.07 ms for incremental checkpoints.

[WHP tracking](src/whp/dirty.rs) missed one host-written RAM page per boot
and another 12 on RV32 or five on ARM in the second interval. Misa combines
both bitmaps and tracks disk changes separately. Incremental captures
require the base disk and earlier changes and remain benchmark-only.

All 288 restores including warm-ups matched the uninterrupted guest at
every remaining check, including RAM before reboot and at final poweroff.
All 144 file round trips passed. Both Linux smoke suites, the
[cross-process shell checks](linux/checkpoint.ps1), the quick benchmarks
and all 232 release tests including WHP passed.

## v0.8.4 — Retain multiple shadow address spaces (complete)

Run the [ARM comparison](README.md#measure-arm-shadow-paging) with
`--arch arm --bench --compare-shadow-roots`. The [shadow backend](src/arm_system/shadow.rs)
keeps up to eight x64 page-table roots keyed by TTBR and privilege.
Compatible 1 MiB section pairs use 2 MiB mappings. Guest TLB maintenance
invalidates all roots. The 8 MiB leaf pool is shared across roots and
each boot or restore starts empty. PCID remains disabled.

The [comparison](benchmarks/v0.8.4/report.md) selected retained roots
with 2 MiB pages for ARM supervisor and Linux guests. Across 11 rounds,
4 KiB retention alone improved both Linux medians by less than 0.5%.
With large pages, disk sessions used 110,734 local x64 faults instead
of 409,898. The fragmented traversal took 6.94% longer than the
single-root control. TLB256 won the SVC, IRQ and TTBR probes.

| Workload | Single root, ms | Retained 2 MiB, ms | Reduction | Wins |
| --- | ---: | ---: | ---: | ---: |
| RAM boot and shell | 557.29 | 517.18 | 7.20% | 10/11 |
| Two-boot disk session | 1122.74 | 1014.55 | 9.64% | 11/11 |

All 144 Linux boots and 240 controlled batches passed including warm-ups.
The [shadow tests](src/arm/program/tests/supervisor/roots.rs) also forced
root eviction and leaf pool exhaustion. All 243 release tests including
WHP, both Linux smoke suites and the cross-process checkpoint checks passed.

## v0.9.0 — Run freestanding RV64IM programs (complete)

Run `cargo run --locked --release -- run tests/fixtures/rv64-checksum.elf --backend all`.
The [Rust fixture](tests/fixtures/rv64-checksum.rs) starts above 4 GiB
and returns `0x7bdef7bdef7bdeef`. Shadow, TLB64, TLB256 and TLB1024
each executed 259 blocks with five translations, six WHP returns and
no cache flushes. Two rebuilds with Rust 1.100.1 produced identical ELFs.

The [RV64IM translator](src/rv64/jit.rs) uses full-width keys and
registers. The [Sv39 walker](src/sv39.rs) checks both canonical halves
and updates accessed and dirty bits in loader-owned page tables.
Shadow data accesses use a separate 512 GiB x64 window backed on demand
by the existing 8 MiB pool. Software TLBs use the full 27-bit VPN.

The [WHP tests](src/rv64/tests/whp.rs) compared single-step and cached
execution with an [independent interpreter](src/rv64/reference.rs),
including all 4 MiB of RAM. They covered arithmetic limits, high and
low addresses with matching low 32 bits, runtime isolation, faulting
accesses and cache exhaustion.

All 256 release tests including WHP passed. All twelve ELF examples,
the three demos, both Linux smoke suites and both cross-process
checkpoint checks passed. The quick benchmarks verified 450 RV32 trials,
300 ARM register trials and 564 profile-guided trials.

## v0.9.1 — Run freestanding RV64IMA programs (complete)

Run `cargo run --locked --release -- run tests/fixtures/rv64-atomics.elf --backend all`.
The [Rust example](tests/fixtures/rv64-atomics.rs) uses `AtomicU32::fetch_add`,
checks both outcomes of `AtomicU64::compare_exchange` and executes `FENCE.I`.
Shadow, TLB64, TLB256 and TLB1024 each returned `0x000000018000002a` in
12 blocks with 12 translations, 13 WHP returns and no code cache evictions.
Two rebuilds with Rust 1.100.1 reproduced both RV64 ELFs byte for byte.

The [atomic helper](src/rv64/atomic.rs) executes LR/SC and all nine AMOs
at both widths inside WHP. The [differential tests](src/rv64/tests/whp/atomics.rs)
checked registers, reservations, traps and all 4 MiB of RAM against the
interpreter. A write through a test alias patched the next cached block.
After `FENCE.I` the new instruction ran and the data mapping stayed warm.

The original checksum still returned `0x7bdef7bdef7bdeef` in 259 blocks
with five translations and six WHP returns on each backend. Clearing the
reservation after stores added 44 bytes of generated code to that example.

All 265 release tests including WHP passed. All thirteen ELF examples,
the three demos, both Linux smoke suites and both cross-process checkpoint
checks passed. The quick benchmarks verified 450 RV32 trials, 300 ARM
register trials and 564 profile-guided trials.

## v0.9.2 — Run freestanding RV64IMAC programs (complete)

Run `cargo run --locked --release -- run tests/fixtures/rv64-atomics-c.elf --backend all`.
The [RV64 runner](README.md#rv64-guest-contract) enables halfword-aligned
instructions for ELFs with `EF_RISCV_RVC`. Zero flags retain the v0.9.1
word alignment and instruction set.

Both builds of the [Rust atomics example](tests/fixtures/rv64-atomics.rs)
returned `0x000000018000002a` on all four backends. Each executed 12 blocks
with 12 translations, 13 WHP returns and no code cache flushes. Enabling
compression reduced the executable `.entry` section by 18 bytes (13.6%).
The [decoder](src/rv64/compressed.rs) expands compressed instructions
before x64 emission. Generated code size stayed the same in this example.

| Build | Guest code, bytes | Shadow x64, bytes | Each software TLB x64, bytes |
| --- | ---: | ---: | ---: |
| RV64IMA | 132 | 1,169 | 1,297 |
| RV64IMAC | 114 | 1,169 | 1,297 |

The [interpreter](src/rv64/reference/compressed.rs) checked the decoder
across all 65,536 halfword patterns. The [WHP tests](src/rv64/tests/whp/compressed.rs)
verified halfword calls, instruction fetches across discontiguous frames,
second-half faults and reservation clearing. A test replaced one cached
word with two compressed instructions through a writable alias. After
[`FENCE.I`](src/rv64/tests/whp/atomics.rs) both instructions ran and
the data mapping stayed warm.

Two rebuilds with Rust 1.100.1 reproduced all three RV64 ELFs byte for
byte. The original checksum returned `0x7bdef7bdef7bdeef` in 259 blocks
with five translations and six WHP returns on each backend.

All 276 release tests including WHP passed. All fourteen ELF examples,
the three demos, both Linux smoke suites and both cross-process checkpoint
checks passed. The quick benchmarks verified 450 RV32 trials, 300 ARM
register trials and 564 profile-guided trials.

## v0.9.3 — Run freestanding RV64GC programs (complete)

Run `cargo run --locked --release -- run tests/fixtures/rv64-float.elf --backend all`.
The [LP64D example](tests/fixtures/rv64-float.rs) computes 6.5 in single
precision and squares it in double precision. With `frm` set to round
upward, conversion to an integer produced 43 and set only the inexact
flag. All four backends returned `0x4045200000000000`, the bits of 42.25.

| Backend | Blocks executed | Translations | Generated x64 bytes | Cache flushes | WHP returns |
| --- | ---: | ---: | ---: | ---: | ---: |
| Shadow | 3 | 3 | 1,316 | 0 | 4 |
| TLB64 | 3 | 3 | 1,444 | 0 | 4 |
| TLB256 | 3 | 3 | 1,444 | 0 | 4 |
| TLB1024 | 3 | 3 | 1,444 | 0 | 4 |

The [FP helper](src/rv64/float.rs) runs inside WHP and returns directly
to the translated block. The release runtime occupies 60 KiB of its
448 KiB allocation and has no Windows imports.
The [WHP tests](src/rv64/tests/whp/float.rs)
ran a cached conversion twice with different rounding modes. They also
checked single-step and cached execution against an
[independent interpreter](src/rv64/reference/float.rs), including all 32 floating-point
registers, `fcsr`, the reservation and all 4 MiB of RAM.

The [arithmetic tests](src/rv64/tests/float.rs) compared results and
flags against a second software FPU across all five rounding modes.
They exposed a binary64 exponent mask error in the [vendored core](vendor/softfloat-pure/README.md).
A regression test covers all ten classification results. The compressed
decoder passed all 65,536 halfword cases including the four double-precision
load and store forms.

Two rebuilds with Rust 1.100.1 reproduced all four RV64 ELFs byte for
byte. The original checksum retained its 259 blocks, five translations
and six WHP returns. Both atomics builds retained their 12 blocks,
12 translations and 13 WHP returns per backend.

All 299 release tests including WHP passed. All fifteen ELF examples,
the three demos, both Linux smoke suites and both cross-process checkpoint
checks passed. The quick benchmarks verified 450 RV32 trials, 300 ARM
register trials and 564 profile-guided trials.

## v0.9.4 — Run RV64GC supervisor programs (complete)

Run `cargo run --locked --release -- run-s tests/fixtures/rv64-supervisor.elf --backend all`.
The [supervisor](tests/fixtures/rv64-supervisor.S) entered the high
canonical half through a 1 GiB mapping. It ran two user programs at
`0x0000000140000000` under different Sv39 roots. The first used double
precision and set the floating-point state to Dirty. The second faulted
on a load at `0x0000000140000002`, resumed after the handler mapped the
data page and patched an addition through a writable alias. All four
backends returned `0x000000000000002b` after `FENCE.I`.

| Backend | Blocks executed | Translations | Generated x64 bytes | Cache flushes | WHP returns |
| --- | ---: | ---: | ---: | ---: | ---: |
| Shadow | 61 | 61 | 7,858 | 0 | 62 |
| TLB64 | 61 | 61 | 9,074 | 0 | 62 |
| TLB256 | 61 | 61 | 9,074 | 0 | 62 |
| TLB1024 | 61 | 61 | 9,074 | 0 | 62 |

The [partition runtime](src/runtime/rv64.rs) checks supervisor instruction
fetches and delivers exceptions inside WHP. The [Sv39 walker](src/sv39.rs)
supports 4 KiB, 2 MiB and 1 GiB leaves. Both shadow paging and software
TLBs cache data in 4 KiB units. See the [guest contract](README.md#rv64-supervisor-guest-contract)
for permission checks, trap state and invalidation rules.

The [WHP tests](src/rv64/tests/whp/supervisor.rs) compared each step and
cached execution with an [independent interpreter](src/rv64/reference/supervisor.rs),
including all registers, privilege, CSRs, reservations and 4 MiB of RAM.
They verified that a fault on the second half of an instruction could
be repaired and retried without a separate host exit. An inaccessible
trap handler exhausted its block budget inside the partition.

Two rebuilds with Rust 1.100.1 reproduced all five RV64 ELFs byte for
byte. The freestanding checksum, both atomics builds and the floating-point
example retained their results, block counts, translations and WHP returns.

All 314 release tests including WHP passed. All sixteen ELF examples,
the three demos, both Linux smoke suites and both cross-process checkpoint
checks passed. The quick benchmarks verified 450 RV32 trials, 300 ARM
register trials and 564 profile-guided trials.

## v0.9.5 — Measure sparse Sv39 shadow paging (complete)

Run `cargo run --locked --release -- bench rv64` to [compare five variants](README.md#measure-sv39-paging).
The [report](benchmarks/v0.9.5/report.md) covers 51 workloads on one host.
For 512 sequential loads within a guest superpage, the experimental
2 MiB shadow policy reduced cold refills from 512 to one. Median time
per load fell 80.37–83.74% across U-mode and S-mode with 2 MiB and 1 GiB
leaves. Warm traversals of the same data showed no consistent advantage.

| Warm sparse loads | Stride | Shadow, ns/load | Shadow 2 MiB, ns/load | TLB1024, ns/load |
| ---: | ---: | ---: | ---: | ---: |
| 512 regions | 2 MiB + 4 KiB | 5.39 | 6.06 | 5.41 |
| 2,048 regions | 2 MiB + 4 KiB | 13.36 | 6.51 | 19.16 |
| 2,048 regions | 2 MiB | 49.00 | 6.10 | 18.57 |

The [sparse pool](src/sv39.rs) held 2,043 leaf tables and five upper
tables at the 2 MiB stride. The prototype needed just the five upper
tables to cover all 2,048 regions. It remains benchmark-only. All four
public backends still cache RV64 data in 4 KiB units.

The [switch tests](src/rv64/bench.rs) include the cost of clearing
instruction dispatch. With one load per switch, 64 switches incurred
191 translations and 192 WHP returns on every variant. The prototype
showed no consistent gain across the three load counts.

All 2,805 measured trials and 255 warm-ups agreed on architectural
state and RAM. All 318 release tests including WHP, sixteen ELF examples,
three demos, both Linux smoke suites and both cross-process checkpoint
checks passed. The quick benchmarks verified 390 RV64 trials, 450 RV32
trials, 300 ARM register trials and 564 profile-guided trials.
All eleven RV32 and ARM Linux quick comparisons passed. Both managed
disks and all three seed images retained their original SHA-256 digests.

## v0.10.0 — Bring up the RV64 SBI machine (complete)

Run `cargo run --locked --release -- run-s tests/fixtures/rv64-sbi.elf --machine rv64-sbi --backend all`.
The [diskless board](src/rv64/board.rs) starts hart 0 in Bare S-mode
with 128 MiB of RAM at `0x80000000`. RV32 and RV64 share the host
[SBI v2.0 services](src/sbi.rs). The [RV64 dispatcher](src/runtime.rs)
delivers timer interrupts inside WHP, including during cached loops.

The [supervisor](tests/fixtures/rv64-sbi.S) entered at `0x80200000`
with the device tree at `0x87e00000`. It printed `Sv39 active` from the
high half, handled one timer interrupt and printed `Timer handled`
before shutdown. All four backends agreed on registers, CSRs, console
bytes and all RAM. Each executed 56 blocks and skipped 99,996 idle ticks
for a total of 100,052 ticks. The 58 WHP returns covered 50 translations
and eight SBI calls.

| Backend | Generated x64 bytes | Cache flushes | PC after shutdown call |
| --- | ---: | ---: | --- |
| Shadow | 4,689 | 0 | `0xffffffc000200194` |
| TLB64, TLB256, TLB1024 | 4,945 each | 0 | `0xffffffc000200194` |

Run `.\tests\rv64-sbi\check.ps1` to reproduce the
[reference boot](README.md#check-the-same-elf-on-qemu). QEMU 10.0.13
and OpenSBI 1.6 passed the same ELF to S-mode with the same entry and
device tree address. Both guest messages and shutdown matched.
Two rebuilds with Rust 1.100.1 reproduced all six RV64 ELFs byte for byte.

The [WHP tests](src/rv64/tests/whp/board.rs) compared each instruction
with the independent interpreter and repeated cached boots in fresh
partitions. They also checked a second deadline above 32 bits and
LR/SC through two aliases of the final physical frame.

All 330 release tests including WHP, seventeen ELF examples, three
demos, both Linux smoke suites and both cross-process checkpoint checks
passed. The quick benchmarks verified 390 RV64 trials, 450 RV32 trials,
300 ARM register trials and 564 profile-guided trials. Both default
Linux quick comparisons passed.

## v0.10.1 — Reach the NetBSD console and timer (complete)

Run `.\netbsd\smoke.ps1` to [boot NetBSD 11.1](README.md#boot-netbsd).
The [release check](netbsd/smoke.ps1) verified the stock GENERIC64 ELF on
QEMU 10.0.13 with OpenSBI 1.6 and twice per Misa backend. Hart 0 entered
Bare S-mode at `0x80200000` with the device tree at `0x87e00000`.
The [loader](src/elf.rs) resolved the virtual entry `0xffffffc000000000`
through the executable segment. The kernel built its own Sv39 mappings,
printed its banner and attached `com0` as the console on PLIC IRQ 10.

All eight Misa boots completed 24,502,093 blocks with no idle skips.
The first timer interrupt arrived at tick 24,501,704. At tick 24,501,750
the handler scheduled tick 24,601,704 through SBI TIME. Its return
address `0xffffffc00000e312` was inside `riscv_timer_intr`. The matching
`SRET` resumed at the interrupted PC `0xffffffc000290582`.
The QEMU trace showed the same handler calling `hardclock`.

| Backend | Translations | Generated x64 bytes | Cache flushes | WHP returns |
| --- | ---: | ---: | ---: | ---: |
| Shadow | 448,015 | 139,936,513 | 133 | 461,663 |
| TLB64, TLB256, TLB1024 | 452,066 each | 188,753,177 each | 180 each | 465,714 each |

All four backends agreed on registers, CSRs, device state, serial bytes,
virtual time and 128 MiB of RAM. The [serial device](src/rv64/board/devices.rs)
transmitted 3,228 bytes across 9,533 UART accesses. Each run also made
98 PLIC accesses. The standalone SBI supervisor retained both messages,
56 blocks and 58 WHP returns per backend and shut down on QEMU.

All 340 release tests including WHP, seventeen ELF examples, three demos,
both Linux smoke suites and both cross-process checkpoint checks passed.
The quick benchmarks verified 390 RV64 trials, 450 RV32 trials, 300 ARM
register trials and 564 profile-guided trials. Both default Linux quick
comparisons passed. The managed disks and three seed images retained
their SHA-256 digests.

## v0.10.2 — Reach an interactive NetBSD shell (complete)

Run `.\netbsd\build.ps1` to prepare the [single-user shell](README.md#boot-netbsd).
Two uncached [disk builds](netbsd/image.sh) produced the same 32 MiB image
with SHA-256 `ebcacb347561685b99200de15c0462bb1dca74d9ab5d0bc2dce8a095b41cc133`.
The stock 11.1 GENERIC64 kernel mounted a 30 MiB FFS partition on `dk0`.
The [RV64 board](src/rv64/board.rs) routes virtio-blk on PLIC IRQ 1 and
the two-way serial console on IRQ 10. Each boot discards its disk copy.

Run `.\netbsd\smoke.ps1 -Shell` to repeat the comparison. QEMU 10.0.13
with OpenSBI 1.6 and all eight Misa boots reached `/rescue/sh`, printed
shell PID 100 and child PID 101, returned to the prompt and powered off.
The [Windows console test](netbsd/console.ps1) verified live input and
console mode restoration after both poweroff and host cancellation.

Each Misa boot executed 28,795,520 blocks and skipped 114,037 idle ticks.
SBI shutdown at PC `0xffffffc000014554` followed 38 timer interrupts and
207 external interrupts. The UART received 79 bytes and transmitted
4,456. The disk served 192 reads totaling 1,496,064 bytes and four flushes
with no errors. The [session](src/rv64/netbsd.rs) compared architectural
and device state, serial bytes, virtual time, 128 MiB of RAM and the
complete disk across all four backends.

| Backend | Translations | Generated x64 bytes | Cache flushes | WHP returns |
| --- | ---: | ---: | ---: | ---: |
| Shadow | 1,823,519 | 683,745,981 | 652 | 1,844,783 |
| TLB64, TLB256, TLB1024 | 1,839,822 each | 944,554,461 each | 901 each | 1,861,086 each |

The diskless timer check and standalone QEMU supervisor still passed.
All 349 release tests including WHP, seventeen ELF examples, three demos,
both Linux smoke suites and both checkpoint checks passed. The quick
comparisons covered 390 RV64, 450 RV32, 300 ARM register and 564
profile-guided trials, plus both default Linux workloads. The Linux
managed disks, Linux seeds and NetBSD seed retained their SHA-256 digests.

## v0.10.3 — Measure memory performance under NetBSD (complete)

Run `.\netbsd\build.ps1 -Rebuild` and `.\netbsd\smoke.ps1 -Bench` before
the [full comparison](README.md#measure-netbsd-boot-and-memory).
Two uncached builds of the disk with the [static probe](netbsd/workload.c)
produced SHA-256 `76f723849e071f59ff84109ad1080e51088e337f181561aedff8cc83416fc802`.
QEMU and all four Misa backends returned checksum `ba250d9a` and powered off.

The [report](benchmarks/v0.10.3/report.md) covers 44 measured trials
and four warm-ups. All 48 boots matched on serial bytes and virtual time.
Each round also checked CPU state at the timing boundaries, final devices,
128 MiB of RAM and the complete disk. The [shared loop](linux/memory.h)
made 524,288 dependent updates to 2,048 pages. Shadow took 36.1% less
time than the fastest software TLB and finished first in all 11 rounds.

| Backend | Median boot to prompt | Median memory time | Memory refills |
| --- | ---: | ---: | ---: |
| Shadow | 7.512 s | 52.90 ms | 12,855 |
| TLB64 | 7.708 s | 83.22 ms | 532,535 |
| TLB256 | 7.691 s | 82.83 ms | 526,382 |
| TLB1024 | 7.693 s | 83.02 ms | 525,866 |

All 354 release tests including WHP, seventeen ELF examples, three demos,
the standalone QEMU supervisor, the NetBSD timer, shell and console checks,
both Linux smoke suites and both checkpoint checks passed. Quick runs
verified 390 RV64, 450 RV32, 300 ARM register and 564 profile-guided
trials plus all eleven Linux comparisons. Both Linux image builds
reproduced every pinned artifact. Both managed Linux disks and all four
seed images retained their pre-test digests.

## v0.10.4 — Faster NetBSD boots through RV64 block reuse (complete)

Run `.\netbsd\smoke.ps1 -CompareCache` for the quick check and
[`--bench --compare-cache`](README.md#measure-netbsd-block-reuse) for the
full comparison. After a first-level dispatch miss, the [RV64 runtime](src/runtime/rv64.rs)
can now recover translated code inside WHP. It checks the full PC, Bare
or Sv39 addressing, compressed instruction setting, fetch permissions
and every saved instruction byte before dispatch.

The [report](benchmarks/v0.10.4/report.md) compares the original code
cache, a larger cache alone and the same larger cache with reuse.
All 132 measured trials and 12 warm-ups agreed on guest behavior.
Each boot to the prompt executed 27,834,630 blocks.

| Backend | Classic | Large | Reuse | Reduction from classic |
| --- | ---: | ---: | ---: | ---: |
| Shadow | 7,599.9 ms | 7,431.8 ms | 905.7 ms | 88.08% |
| TLB64 | 7,827.0 ms | 7,589.9 ms | 941.0 ms | 87.98% |
| TLB256 | 7,818.0 ms | 7,575.8 ms | 927.8 ms | 88.13% |
| TLB1024 | 7,813.9 ms | 7,577.7 ms | 936.0 ms | 88.02% |

Reuse exceeded the 20% median boot improvement target on every backend
and beat the larger cache alone in all 44 boot pairs. It is now the
default for NetBSD disk sessions and adds 8 MiB outside guest RAM.
On shadow, boot translations fell from 1,454,910 to 66,498. The shuffled
memory loop fell from 53.34 to 31.92 ms with the same 12,855 data refills.

All 365 release tests including WHP, seventeen ELF examples, three demos,
the standalone QEMU supervisor and the NetBSD timer, shell, console,
memory and cache checks passed. Both Linux smoke and checkpoint suites
passed. Quick comparisons verified 390 RV64, 450 RV32, 300 ARM register
and 564 profile-guided trials plus all eleven Linux comparisons. Both
managed disks and all four seed images retained their SHA-256 digests.

## v0.10.5 — Boot a persistent NetBSD system (complete)

Run `cargo run --locked --release -- netbsd target/misa-netbsd/netbsd-GENERIC64 --shell`
with the v0.10.3 or v0.10.4 images. The [single-user session](README.md#boot-netbsd)
remounts the FFS root writable and gives `/tmp` a fresh tmpfs on every
boot. Use `reboot -q` to restart and `halt -pq` to save and exit.
`--disposable` retains the original read-only shell.

The [disk manager](src/rv64/netbsd/disk.rs) holds a session lock across
reboots and publishes a complete image at `.misa/netbsd/rootfs.img` after
each clean unmount and SBI reset. Host cancellation discards the current
boot's private changes. The [Windows console check](netbsd/console.ps1)
verified repeated reboots, exclusive access, reopening the image on
TLB256 after a shadow session and rollback on cancellation.

Run `.\netbsd\smoke.ps1 -Reboot` for the [QEMU reference](netbsd/reference.py)
and two reboot pairs per Misa backend. The guest wrote and synced a file,
rebooted, checked the exact contents and verified that its temporary file
was gone. All four backends matched at both resets on serial output,
architectural and device state, virtual time, 128 MiB of RAM and all
32 MiB of disk. No block requests failed.

| Reset | Ticks | Timer IRQs | External IRQs | Reads | Writes | Bytes written | Flushes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Reboot | 30,774,662 | 56 | 239 | 204 | 13 | 43,008 | 4 |
| Poweroff | 30,723,259 | 55 | 233 | 203 | 6 | 16,384 | 4 |

All 370 release tests including WHP, seventeen ELF examples, three
demos and the standalone QEMU supervisor passed. The NetBSD timer,
disposable shell, memory and cache checks passed, as did both Linux
smoke and checkpoint suites. Quick benchmarks verified 390 RV64,
450 RV32, 300 ARM register and 564 profile-guided trials plus all
eleven Linux comparisons. Both managed Linux disks and all four
seed images retained their pre-test SHA-256 digests.

## Planned milestones

Keep the RV32 and ARM Linux workloads as regression tests.
Pair each experiment with the current implementation on the same host.
Compare guest state, serial output, virtual time and disk contents before
interpreting timings. Publish the costs as well as the gains, including
results that leave the defaults unchanged.

### v0.10.x — Run BSD guests on a shared RISC-V platform

Target NetBSD first, then FreeBSD and OpenBSD. Reuse one RV64 machine
with SBI, a device tree, interrupt controller, timer, serial console and
virtio devices. Validate each guest's boot protocol against a reference
machine. Add firmware support such as UEFI as guests require it.

For each guest, progress from console and timer checks to a shell, process
creation, memory workloads and persistent disk I/O across reboot. Repeat
the WHP experiments across operating systems to see which gains generalize.
Future experiments include notification ports for asynchronous device I/O
and multiple virtual processors for parallel guest execution.

## ARMv5TE guest support

Keep register placement, helper calls, dispatch and state synchronization
in the [x64 backend](src/execution.rs).
Keep ARM instruction semantics, exception state and address translation in
the guest implementation. Retain the tests for 64-bit keys and register
values so a future AArch64 frontend can reuse the backend. ARMv5TE still
uses the 32-bit guest memory window.
