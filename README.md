# Misa

Misa (Multiple ISA) is an experimental CPU emulator built around dynamic binary
translation and Windows Hypervisor Platform (WHP). The long-term goal is to run
non-native Linux distributions on Windows.

Misa runs freestanding RV32I ELF programs. It translates RV32I to x64 and
executes the generated code alongside a Rust runtime at Ring 0 **inside a
WHP partition**. It explores whether the x64 MMU can accelerate RISC-V
Sv32 data accesses.

The [v0.1.3 measurements](benchmarks/v0.1.3/report.md) compare selective
shadow clearing with the original 8 MiB clear and three software TLB sizes.
The [roadmap](ROADMAP.md) covers RV32IMA, Linux bring-up and the ARMv5TE
experiment.

## Run an RV32I program

Use x64 Windows with Windows Hypervisor Platform enabled, an active hypervisor,
the Rust `x86_64-pc-windows-msvc` toolchain and MSVC build tools. Cargo builds
and embeds the runtime using `rustc` and the toolchain's `rust-lld`.

```powershell
cargo run --release -- run tests/fixtures/checksum.elf --backend all
```

Expect `result = 0x6b5ad6ad` on each backend. The [example](tests/fixtures/checksum.rs)
uses a stack slot and a zero-initialized accumulator. It calls a function
on another page, rotates the accumulator left by five bits before adding
each byte from 0 through 255, then returns and reports the result.

Use `misa run program.elf` for the default shadow backend or add
`--backend tlb64`, `tlb256`, `tlb1024` or `all`. With `all`, Misa checks the
outcome, registers, PC, trap state and all 4 MiB of RAM across fresh partitions.

### Guest contract

- Build a static little-endian ELF32 RISC-V executable for RV32I and ILP32
  (`ET_EXEC`, zero ELF flags). Supply your own entry point. Dynamic loading,
  TLS, Linux system calls and runtime relocations are unsupported.
- The [loader](src/elf.rs) maps `PT_LOAD` segments at their virtual addresses,
  copies file bytes and zero-fills the rest. Use separate 4 KiB pages for
  each segment and match file and virtual page offsets. Supported permissions
  are R, RW, X and RX. The aligned entry instruction must be in executable
  file data. Code mappings stay fixed for the entire run.
- The image, page tables and 64 KiB stack share 4 MiB of guest RAM.
  The stack grows down from `sp = 0x80000000` with one unmapped guard page
  below it. All other integer registers start at zero.
- To finish, place the unsigned 32-bit result in `a0`, set `a7 = 0x4d495341`
  and execute `ECALL`. Misa prints the full value and exits successfully.
  Other environment calls, breakpoints and faults stop the program, report
  the guest PC, `scause` and `stval`, and return a failing process status.

### Rebuild the example

The [ELF](tests/fixtures/checksum.elf) is included for normal builds and
tests. To regenerate it with the [linker script](tests/fixtures/checksum.ld)
and Rust's bundled linker, run these commands from the repository root.
The included binary was built with Rust 1.100.1.

```powershell
rustup target add riscv32i-unknown-none-elf
.\tests\fixtures\build.ps1
```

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

## How the prototype works

1. The [host](src/machine.rs) sets up one x64 virtual processor in long mode.
   The low 4 GiB of its linear address space are reserved for RV32 virtual
   addresses. A separate mapping above 4 GiB gives the runtime access to the
   state, stack, code cache, page tables and guest RAM.
2. The [dispatcher](src/runtime.rs) checks a 4,096-entry direct-mapped
   table tagged with full guest PCs. On a miss the host checks Sv32 execute
   permission and [translates](src/jit.rs) up to 64 instructions within one
   page. Control transfers end the block. On a hit the dispatcher jumps
   directly to cached code. When a new block would overflow the 1 MiB code
   cache the host clears the dispatch table before reusing the space.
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
5. Both paths route denied accesses to the runtime's trap entry.
   External programs stop with the faulting registers intact.
   Built-in programs run a small handler at `stvec`
   that reads `sepc`, `scause` and `stval` into `t0` through `t2`, then stops at
   `EBREAK`. The host verifies the values.

## Scope

Misa implements the RV32I base instructions on one hart in a fixed S-mode
Sv32 context with SUM and MXR clear. Misaligned instruction targets, halfwords
and words trap. `FENCE` has no work to do with one hart and ordinary RAM.
The [demos](src/demo.rs) and benchmarks additionally support three CSR reads,
global `SFENCE.VMA` and a terminating `EBREAK`. With shadow paging a two-level
bitmap tracks which of the 2,048 leaf tables received mappings. A global
fence clears each marked 4 KiB table once and always reloads CR3, even when
the bitmap is empty. Software backends clear their active TLB entries.
Demos and external programs have a 100,000-block limit. Benchmarks derive
a checked block budget from their loop counts.

Multiplication, atomics, compressed instructions, `FENCE.I`, full privileged
execution, devices and Linux boot remain future work.

## Tests

```powershell
cargo test
cargo test --release -- --include-ignored
cargo clippy --all-targets -- -D warnings
cargo fmt --all -- --check
```

The first command runs host-side tests, including the checksum ELF in an
[independent Rust interpreter](src/reference.rs). The second also creates WHP
partitions. [Differential tests](src/reference/whp.rs) compare the JIT with the
interpreter after each instruction on all four backends and the full-clear
benchmark baseline. A mismatch identifies the backend, guest PC, instruction
and differing value. The tests repeat the programs with normal blocks,
compare final RAM and registers, and exercise dispatch collisions, cache
eviction, traps, selective invalidation and the demo and benchmark counters.
