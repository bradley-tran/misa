# Misa

Misa (Multiple ISA) is an experimental CPU emulator built around dynamic binary
translation and Windows Hypervisor Platform (WHP). The long-term goal is to run
non-native Linux distributions on Windows.

The first prototype translates a small subset of RV32 to x64 and runs the
translated code alongside a freestanding Rust runtime at Ring 0 **inside a WHP
partition**. It explores whether the x64 MMU can accelerate RISC-V Sv32 data
accesses. ARMv5TE and direct register mapping remain future experiments.

The [draft roadmap](ROADMAP.md) covers the software TLB comparison, RV32IMA,
Linux bring-up and the ARMv5TE experiment.

## Run the demos

Use x64 Windows with Windows Hypervisor Platform enabled, an active hypervisor,
the Rust `x86_64-pc-windows-msvc` toolchain and MSVC build tools. Cargo builds
and embeds the runtime using `rustc` and the toolchain's `rust-lld`.

```powershell
cargo run --release
```

Each demo starts a fresh partition and checks its own result. To select one,
run `cargo run --release -- protect` or substitute another name from the table.

| Demo | Expected result |
| --- | --- |
| `sum` | Sum 8 down to 1 in guest RAM. Verify 36, the accessed and dirty bits, and reuse of a cached loop. |
| `protect` | Try to write through a read-only alias. The RV32 handler reads the saved PC, cause and address. Memory stays unchanged. |
| `remap` | Change a guest PTE and execute `SFENCE.VMA x0, x0`. Reading the same virtual address returns 0 before the change and 42 afterward. |

The output counts executed blocks, generated blocks, emitted bytes, local x64
page faults and returns from `WHvRunVirtualProcessor`. The last counter measures
returns to the Windows application. It cannot measure internal hypervisor
transitions. The demos check correctness and do not establish a speedup over a
software TLB.

## How the prototype works

1. The [host](src/machine.rs) sets up one x64 virtual processor in long mode.
   The low 4 GiB of its linear address space are reserved for RV32 virtual
   addresses. A separate mapping above 4 GiB gives the runtime access to the
   state, stack, code cache, page tables and guest RAM.
2. The [dispatcher](src/runtime.rs) looks up the guest PC. On a miss it signals
   the host with an I/O port exit. The [translator](src/jit.rs) checks and
   translates a basic block on demand. The dispatcher can jump to cached
   blocks without returning to the host.
3. Generated loads and stores use x64 address-size overrides. On a missing
   shadow mapping, the partition's vector 14 handler calls the shared
   [Sv32 walker](src/sv32.rs), installs a 4 KiB x64 page-table entry and
   retries the instruction with `IRETQ`. A writable guest page with a clear
   dirty bit is initially mapped read-only after a load.
4. On a denied access, the handler redirects the saved x64 instruction pointer
   to the runtime's trap entry. The guest runs a small handler at `stvec`
   that reads `sepc`, `scause` and `stval` into `t0` through `t2`, then stops at
   `EBREAK`. The host verifies the values.

## Scope

The [built-in programs](src/demo.rs) use one fixed 4 KiB instruction page,
4 MiB of guest RAM, one hart and a fixed S-mode Sv32 context with SUM and MXR
clear. The translator handles `LUI`, `ADDI`, `ADD`, `LW`, `SW`, `BEQ`, `BNE`,
three read-only CSR operations, global `SFENCE.VMA` and a terminating `EBREAK`.
The global fence clears all 8 MiB of shadow leaf entries and reloads CR3.
Misaligned words trap. A 100,000-block budget bounds guest loops.

There is no general binary loader, mutable instruction mapping, full privileged
ISA, device model or Linux boot support yet.

## Tests

```powershell
cargo test
cargo test --release -- --include-ignored
cargo clippy --all-targets -- -D warnings
```

The first command runs the decoder and Sv32 tests. The second also creates
real WHP partitions for the demos, misaligned accesses, address wrapping and
the execution limit.
