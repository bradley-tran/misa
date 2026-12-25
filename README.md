# Misa

Misa (Multiple ISA) is an experimental CPU emulator built around dynamic binary
translation and Windows Hypervisor Platform (WHP). The long-term goal is to run
non-native Linux distributions on Windows.

Misa translates a small subset of RV32 to x64 and runs the
translated code alongside a freestanding Rust runtime at Ring 0 **inside a WHP
partition**. It explores whether the x64 MMU can accelerate RISC-V Sv32 data
accesses. ARMv5TE and direct register mapping remain future experiments.

The [v0.1.1 measurements](benchmarks/v0.1.1/report.md) compare shadow paging
with three software TLB sizes. The [roadmap](ROADMAP.md) covers RV32IMA,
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

The full run uses 199 cases, four backends, one discarded warm-up round
and 11 measured rounds. Each trial starts a fresh partition. The benchmark
records startup and translation separately, primes the backing pages, then
times cached guest code with cold and warm mappings. It checks guest results
and counters after each phase. Windows PowerShell reads CPU and OS metadata
from the local registry once before measurement.

Find `host.json`, `samples.csv`, `summary.csv` and `comparison.md` under
`target/misa-bench/`. The comparison shows crossover intervals for sequential
and shuffled page traversals, first writes and repeated remaps. The summary
also includes the clear, fence, countdown and empty-return controls.
Use `cargo run --release -- bench --quick` for a 24-case, three-round smoke
run in `target/misa-bench/quick/`. See the [reference report](benchmarks/v0.1.1/report.md)
for timing boundaries, units, noise handling and interpretation.

## How the prototype works

1. The [host](src/machine.rs) sets up one x64 virtual processor in long mode.
   The low 4 GiB of its linear address space are reserved for RV32 virtual
   addresses. A separate mapping above 4 GiB gives the runtime access to the
   state, stack, code cache, page tables and guest RAM.
2. The [dispatcher](src/runtime.rs) looks up the guest PC. On a miss it signals
   the host with an I/O port exit. The [translator](src/jit.rs) checks and
   translates a basic block on demand. The dispatcher can jump to cached
   blocks without returning to the host.
3. Shadow loads and stores use x64 address-size overrides. On a missing
   shadow mapping, the partition's vector 14 handler calls the shared
   [Sv32 walker](src/sv32.rs), installs a 4 KiB x64 page-table entry and
   retries the instruction with `IRETQ`. A writable guest page with a clear
   dirty bit is initially mapped read-only after a load.
4. For software TLBs the JIT emits a size-specific index and tag check.
   A hit adds the entry's address bias to the guest address. A miss calls
   the same walker inside the partition. A separate write tag forces the
   first store to a clean mapping through the walker to set the dirty bit.
5. Both paths route denied accesses to the runtime's trap entry.
   The guest runs a small handler at `stvec`
   that reads `sepc`, `scause` and `stval` into `t0` through `t2`, then stops at
   `EBREAK`. The host verifies the values.

## Scope

The [built-in programs](src/demo.rs) use one fixed 4 KiB instruction page,
4 MiB of guest RAM, one hart and a fixed S-mode Sv32 context with SUM and MXR
clear. The translator handles `LUI`, `ADDI`, `ADD`, `LW`, `SW`, `BEQ`, `BNE`,
three read-only CSR operations, global `SFENCE.VMA` and a terminating `EBREAK`.
The global fence clears all 8 MiB of shadow leaf entries and reloads CR3
or clears just the active software TLB entries. Misaligned words trap.
The demos have a 100,000-block limit. Benchmarks derive a checked block
budget from their loop counts.

There is no general binary loader, mutable instruction mapping, full privileged
ISA, device model or Linux boot support yet.

## Tests

```powershell
cargo test
cargo test --release -- --include-ignored
cargo clippy --all-targets -- -D warnings
cargo fmt --all -- --check
```

The first command runs host-side tests. The second also creates real WHP
partitions to check the demos, trap behavior, execution limits, TLB collisions,
fence boundaries, workload results and counters across all four backends.
