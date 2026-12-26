# Misa

Misa (Multiple ISA) is an experimental CPU emulator built around dynamic binary
translation and Windows Hypervisor Platform (WHP). The long-term goal is to run
non-native Linux distributions on Windows.

Misa runs freestanding RV32IMA ELF programs on one emulated hart. Use
`misa run` for a fixed memory layout or [`misa run-s`](#run-a-supervisor-program)
to manage page tables, run user code and handle exceptions in the guest.
Misa translates RISC-V instructions to x64 and executes the generated code
alongside a Rust runtime at Ring 0 **inside a WHP partition**. It explores
whether the x64 MMU can accelerate RISC-V Sv32 data accesses.

The [v0.1.3 measurements](benchmarks/v0.1.3/report.md) compare selective
shadow clearing with the original 8 MiB clear and three software TLB sizes.
The [roadmap](ROADMAP.md) covers Linux bring-up and the ARMv5TE experiment.

## Run a program with fixed mappings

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
outcome, registers, PC, privilege, CSRs, reservation and all 4 MiB of RAM
across fresh partitions. Both ELF commands accept the same backend options.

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

## Run a supervisor program

```powershell
cargo run --release -- run-s tests/fixtures/supervisor.elf --backend all
```

Expect `result = 0x0000002b` (43) on each backend. The
[supervisor fixture](tests/fixtures/supervisor.S) builds two Sv32 roots and
enters U-mode at `0x40000000` in each. The first program computes 10 + 1.
The second faults on its load at `0x40000004`. The supervisor maps the
missing data page, issues `SFENCE.VMA` and uses `SRET` to retry that load.
The program computes 40 + 2, patches its addition through a writable alias,
executes `FENCE.I` and repeats the calculation with 3. The fixture reports
`0xffffffff` if a guest-side check fails.

### Supervisor guest contract

- Use the same static ELF32 format. Link each nonempty `PT_LOAD` with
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

## Rebuild the examples

Both [checksum.elf](tests/fixtures/checksum.elf) and
[supervisor.elf](tests/fixtures/supervisor.elf) are included for normal builds
and tests. The [build script](tests/fixtures/build.ps1) uses Rust's bundled
assembler and linker. It enables M, A, Zicsr and Zifencei for the supervisor
example. To regenerate both binaries with Rust 1.100.1, run these commands
from the repository root.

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
   table tagged with full guest PCs. On a miss the host checks the current
   fetch permissions and [translates](src/jit.rs) up to 64 instructions within one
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
5. Fetch faults, denied data accesses and instruction exceptions use the
   same [trap logic](src/guest.rs). For supervisor guests, privilege changes,
   `satp` writes and every form of `SFENCE.VMA` invalidate all data mappings
   and dispatch entries. Changes to SUM or MXR clear just the data mappings.
   `FENCE.I` clears just the dispatch entries. Each of these operations
   ends the block so the next instruction sees the updated context.
   The reported code cache flush count tracks capacity evictions.

## Scope

Both runners support RV32IMA and `FENCE.I`. Misaligned instruction targets,
halfwords and words trap. The JIT emits native multiply and divide sequences.
The partition runtime executes LR/SC and all nine word AMOs through the
guest page walker. One reservation covers an aligned physical word. A new
LR replaces it. SC, other committed stores, AMOs, traps, `SRET` and `satp`
writes clear it. Even a failed SC checks write permission and sets A/D on
a permitted Sv32 translation. With one hart and ordinary RAM, `FENCE` and the
atomic acquire/release bits need no additional synchronization.

The [demos](src/demo.rs) and benchmarks additionally support three CSR reads,
global `SFENCE.VMA` and a terminating `EBREAK`. Their code stays immutable,
so these fences only clear data mappings. With shadow paging a two-level
bitmap tracks which of the 2,048 leaf tables received mappings. A global
fence clears each marked 4 KiB table once and always reloads CR3, even when
the bitmap is empty. Software backends clear their active TLB entries.
Demos and external programs have a 100,000-block limit. Each failed fetch
also consumes one block, bounding faults in the handler itself. Benchmarks
derive a checked block budget from their loop counts.

Compressed instructions, M-mode, interrupts, SBI, devices, Linux boot
and multiple harts remain outside this release.

## Tests

```powershell
cargo test
cargo test --release -- --include-ignored
cargo clippy --all-targets -- -D warnings
cargo fmt --all -- --check
```

The first command runs host-side tests, including both ELFs in an
[independent Rust interpreter](src/reference.rs) with its own Sv32 walker.
The second also creates WHP
partitions. [Differential tests](src/reference/whp.rs) compare the JIT with the
interpreter after each instruction on all four backends and the full-clear
benchmark baseline. Each step checks guest state and all RAM, including
page table updates. A mismatch identifies the backend, guest PC, instruction
and differing value. The tests repeat the programs with normal blocks,
compare final RAM and registers, and exercise dispatch collisions, cache
eviction, traps, selective invalidation and the demo and benchmark counters.
