# Misa roadmap

**Current roadmap for Misa.** The first goal is to find out when WHP shadow paging pays off.
The first Linux target is a reproducible, single-hart RV32 system that reaches
an interactive shell. Version numbers indicate proposed order.

## v0.1.0 — Working baseline

The [three demos](src/demo.rs) exercise cached dispatch, Sv32 fault handling
and remapping inside a WHP partition. They use a fixed instruction page, 4 MiB
of guest RAM and a terminal trap handler. Keep all three as regression tests.

## v0.1.1 — Compare shadow paging with a software TLB

**Question.** How many accesses per mapping does shadow paging need to break
even, and how does that change when the guest frequently invalidates mappings?

1. Separate the demos' architectural checks from expectations about x64 page
   faults and block counts. Both backends must agree on registers, memory,
   accessed and dirty bits, and the guest-visible trap state.
2. Add a software TLB to the translated load/store path. Run hits and refills
   inside the same WHP partition, sharing the [Sv32 walker](src/sv32.rs),
   guest programs and block dispatcher. Keep the current shadow path intact
   for the first comparison.
3. Sweep working-set size and accesses per mapping. Include warm sequential
   reads, seeded random page walks, first writes and repeated remaps. Measure
   the current 8 MiB shadow-table clear separately.
4. Record cold startup, translation time and steady-state time per guest
   access separately. Count refills, local x64 faults, invalidations and
   returns to the Windows application. Save the host CPU, Windows build,
   workload parameters, raw samples, median and spread.

**Done when** one command reproduces the comparison and a checked-in report
identifies where each backend wins or where the results are inconclusive.
Use the measured bottleneck to choose the next optimization. Revisit
host-side GPA remapping as a third baseline if refill cost dominates.

## v0.1.2 — Run external RV32I programs

- Load small, statically linked RV32 ELF files. Validate segments, set up a
  stack and define how a test program reports its result.
- Complete RV32I execution, including indirect control flow, byte and halfword
  accesses, and precise exceptions. Replace the single-page dispatcher with
  a bounded cache that handles multiple executable pages.
- Compare register, memory and trap results against an independent reference
  such as Spike. Report the first differing guest PC and instruction.

**Done when** a cross-compiled program calls a function on another page,
returns and prints or reports the expected checksum. Run the same program
and instruction tests through both memory backends.

## v0.2.0 — RV32IMA and supervisor execution

- Implement multiply and divide edge cases, LR/SC and atomic memory operations.
  Keep one hart for this milestone.
- Support U/S transitions, CSR access checks, trap return, bare addressing,
  `satp` switches and [Sv32 permission changes](https://docs.riscv.org/reference/isa/priv/supervisor.html).
- Make block lookup respect address space and execute permission. Test
  remapping executable pages with `SFENCE.VMA` and changing instruction bytes
  with [`FENCE.I`](https://docs.riscv.org/reference/isa/unpriv/zifencei.html).

**Done when** a supervisor test switches two address spaces using the same
virtual PC, catches and repairs a user page fault, then resumes the faulting
instruction with `SRET`. Verify both the new code and the new data are visible.

## v0.3.0 — Reach the Linux console

Pin a kernel revision, toolchain, ISA configuration and device tree. Start
with direct S-mode entry and a small emulated SBI implementation. Follow the
[Linux RISC-V boot requirements](https://docs.kernel.org/arch/riscv/boot.html)
for register state, disabled paging and RV32 image alignment. Add configurable
RAM, a serial console, [SBI timer support](https://docs.riscv.org/reference/sbi/ext-time.html)
and interrupt delivery that also works during a cached loop.

**Done when** a scripted boot captures the kernel banner, survives enabling
Sv32 and reaches timer initialization. Preserve the serial log and last guest
PC on timeout.

## v0.3.1 — Reach an interactive shell

Build a matching BusyBox initramfs. Boot to `/init`, run a child process,
verify a file checksum, sleep and wake on a timer, then shut down cleanly.

**Done when** the complete serial session passes unattended on repeated boots
from a clean checkout using documented image build steps.

## v0.4.0 — Boot a persistent Linux system

Choose a compatible RV32 root filesystem and document its ISA and ABI
requirements. Add a block device and the interrupt support its driver uses.
Repeat the MMU comparison with kernel boot and a userspace workload.

**Done when** a guest writes a file, reboots, verifies its contents and
reports timings for both memory backends.

## Independent experiment — ARMv5TE register mapping

Once the v0.1.1 measurement harness is available, compare fixed ARM-to-x64
register assignments with memory-backed guest registers on identical ARM
instruction traces. Start with arithmetic, conditional execution and
loads/stores. Account for the guest PC, flags and x64 registers reserved by
the runtime.

**Done when** both strategies produce identical guest state and a report
compares spills, generated code size and execution time. This experiment
can proceed independently of Linux bring-up.
