# ARMv5TE register mapping inside WHP

**Keep the register map configurable.** On this Ryzen 7 4800H, pinning
r0–r3 cut the median time of a dependent r0/r1 arithmetic loop by 65%
on both backends. Moving the same operations to r4/r5 removed the benefit.
Pinning through r5 restored it. The short loop and sequential copy showed
little reason to reserve eight registers unconditionally.

[Samples](samples.csv) · [Quartiles and paired differences](summary.csv) ·
[Host](host.json) · [Trace generator](../../src/arm/traces.rs) ·
[Measurement code](../../src/arm/measure.rs)

## What changed

All five variants run the same little-endian ARM-state words. The
[translator](../../src/arm.rs) uses the same scratch registers, flag
representation and instruction selection throughout. It emits MOVs for
register transfers even when the operand lives in a host register.
The [register plan](../../src/execution.rs) selects their locations.

| Variant | Dispatch and helpers | Persistent bindings |
| --- | --- | --- |
| legacy | RV32 lookup convention with a 32-bit PC, R12 for refill and R13 for traps | None |
| memory | 64-bit key and context-relative helper addresses | None |
| fixed4 | Same as memory | r0–r3 in EBP, EDI, ESI, R12D |
| fixed6 | Same as memory | Also r4–r5 in R13D, R9D |
| fixed8 | Same as memory | Also r6–r7 in R10D, R11D |

The legacy control uses the RV32 dispatch macro with the experiment's
context offsets and flat RAM helpers. All variants pretranslate the
same blocks. The first block begins at the same x64 address. R15 points
to the context, R14 to dispatch, RSP to the runtime stack and RBX to the
software TLB. Dispatch may overwrite RAX, RCX and RDX. Entry loads the
bindings once. Every ordinary exit, budget stop, miss and guest fault
publishes the live values. Cached block transitions preserve them.

The key contains the current ARM address. The translator records it before
a potentially faulting access and computes ARM branch targets from PC + 8.
It keeps N, Z, C and V in four separate bytes. A failed predicate skips
all side effects. A post-indexed transfer updates the base only after
a successful access.

## Warm execution

Median nanoseconds per guest loop iteration, including dispatch and a
share of one WHP return. Each row has 11 measurements per variant.
Compare memory against legacy for the ABI change, then compare the fixed
plans against memory for register placement. Small differences can be
within host timing noise.

| Loop | Backend | Legacy | Memory | Fixed 4 | Fixed 6 | Fixed 8 |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| short | shadow | 2.89 | 2.94 | 2.96 | 2.85 | 2.90 |
| short | tlb256 | 2.87 | 2.87 | 2.85 | 2.85 | 2.85 |
| chain | shadow | 19.80 | 18.27 | 6.42 | 6.42 | 6.33 |
| chain | tlb256 | 18.91 | 18.41 | 6.40 | 6.53 | 6.51 |
| independent | shadow | 8.42 | 8.40 | 6.39 | 6.38 | 6.36 |
| independent | tlb256 | 8.50 | 9.90 | 7.92 | 6.54 | 6.40 |
| high | shadow | 18.47 | 19.22 | 19.50 | 6.54 | 6.40 |
| high | tlb256 | 18.72 | 18.65 | 19.20 | 6.40 | 7.05 |
| mixed | shadow | 6.43 | 6.41 | 6.38 | 6.63 | 6.38 |
| mixed | tlb256 | 6.40 | 6.40 | 6.37 | 6.58 | 6.33 |
| conditional | shadow | 9.77 | 9.18 | 8.93 | 8.71 | 8.44 |
| conditional | tlb256 | 9.38 | 8.90 | 8.74 | 8.23 | 9.40 |
| guard | shadow | 3.80 | 4.07 | 3.88 | 3.92 | 3.85 |
| guard | tlb256 | 4.74 | 4.53 | 4.54 | 4.78 | 4.75 |
| copy | shadow | 4.49 | 4.53 | 4.77 | 4.97 | 4.68 |
| copy | tlb256 | 6.03 | 6.46 | 6.67 | 6.58 | 6.17 |
| shuffled | shadow | 13.68 | 14.75 | 13.33 | 13.71 | 12.08 |
| shuffled | tlb256 | 16.12 | 14.85 | 14.48 | 14.81 | 12.82 |

- **Dependency chains.** Chain alternates eight ADD/EOR pairs on r0/r1.
  Fixed4 beat memory in all 11 warm pairs on each backend. The middle
  half of the paired differences on shadow spanned −13.44 to −11.45 ns.
  High repeats the same sequence on r4/r5. Its fixed4 difference spanned
  −0.51 to +1.19 ns, falling to −13.29 to −11.40 ns with fixed6.
- **Independent work.** Independent and mixed each execute 16 adds into
  four and eight accumulators respectively. For mixed on shadow, fixed8
  removes 2,097,152 register-file accesses per batch, yet the paired
  median change is just −0.02 ns per iteration. Short has one add before
  the loop control. Its memory-minus-legacy paired median is +0.009 ns
  on shadow and +0.002 ns on tlb256.
- **Predication.** Conditional alternates EQ and NE arithmetic using TST.
  Guard sums 65,535 words. On the final iteration SUBS clears carry, so
  the conditional load at the first address beyond RAM must do nothing.
  Fixed4 eliminates register-file traffic in guard's loop body, with
  little change in elapsed time.
- **Memory.** Copy reads a word, mixes it into an accumulator and writes
  the result through a second pointer. Shuffled follows a dependent
  pointer in r7 through a seeded cycle of 512 pages. Fixed8 beat memory
  in 10 of 11 warm pairs on each backend. Cold shuffled medians for
  memory and fixed8 were 71.80 and 72.35 ns on shadow, 69.67 and 70.95 ns
  on tlb256. The warm advantage did not carry over to the cold medians.

## Generated code and spills

Emitted x64 bytes include the entry and exit stubs, the terminal block
and inline miss paths. The shared runtime image is excluded.

| Loop | Backend | Legacy | Memory | Fixed 4 | Fixed 6 | Fixed 8 |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| chain | shadow | 311 | 314 | 250 | 266 | 282 |
| high | shadow | 311 | 314 | 346 | 314 | 330 |
| guard | shadow | 177 | 182 | 198 | 214 | 230 |
| copy | tlb256 | 359 | 370 | 390 | 421 | 462 |
| shuffled | shadow | 144 | 149 | 181 | 195 | 208 |
| shuffled | tlb256 | 212 | 219 | 251 | 273 | 302 |

Register reads and writes count transfers to the unpinned guest register
file, reconstructed from executed operands in the interpreter. Post-index
writeback reads its base a second time. PC, flags, guest RAM, entry loads
and exit stores are separate. Spill and reload counts are derived from
verified refills and the number of live volatile bindings. These are
logical saves of pinned registers. They exclude compiler-generated
prologues in Rust helpers and do not require instrumentation in the loop.

| Shuffled, per batch | Refills | Fixed 4 spills | Fixed 6 spills | Fixed 8 spills |
| --- | ---: | ---: | ---: | ---: |
| Shadow cold | 512 | 0 | 512 | 1,536 |
| Shadow warm | 0 | 0 | 0 | 0 |
| TLB256 cold or warm | 65,536 | 0 | 65,536 | 196,608 |

Each spill has a matching reload. The two memory-backed controls have
zero pinned values. The shadow fault handler always saves seven volatile
GPRs, so preserving the R9–R11 bindings adds no instructions to that
frame. Software refills emit saves and restores for those bindings.
Fixed8 adds 24 bytes per software refill site compared with fixed4,
plus 32 bytes in entry and exit code for the four additional bindings.

## Method and limits

Run `cargo run --locked --release -- bench arm`. Each workload and
backend has one discarded warm-up round followed by 11 measured rounds
with rotating variant order. All 1,100 measured trials ran in fresh
partitions. Each primes the terminal block and copies input RAM outside
the timer. The first timed batch starts with empty data mappings. The
second retains those mappings while restoring input registers and RAM.
Cold timings can include first access to WHP backing pages. Each timed
interval covers one synchronous VP run. The empty control runs only
BKPT and reports whole-return time. The other batches execute 65,536
iterations. No control time is subtracted.

The [reference interpreter](../../src/arm/reference.rs) independently
decodes the trace words and models the sequence of page visits. All
2,200 measured batches matched its r0–r14, PC, NZCV, stop reason, fault
state, block budget, refill counts and 4 MiB of RAM. The summary uses
linear-interpolated quartiles and within-round differences in ns per
iteration, variant minus the named baseline.

These traces exercise a small ARMv5TE integer subset on one host. They
do not establish an application-wide speedup or the best mapping for
a compiler-generated program. A useful next comparison would pin the
most frequently used registers from a separate training workload and
evaluate the plan on unseen traces.
