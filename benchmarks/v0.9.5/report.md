# Misa v0.9.5 — Sparse Sv39 shadow paging

[All medians](comparison.md) · [Raw samples](samples.csv) · [Quartiles and paired differences](summary.csv) · [Host and parameters](host.json)

**A 2 MiB shadow mapping cut local x64 faults from 512 to one** on
the first sequential pass over 512 pages within a guest superpage.
Median time per load fell 80.37–83.74% across low user and high
supervisor addresses. With data mappings already cached, the same
loops showed no consistent benefit.

The prototype remains benchmark-only. It saved 87.56% on a warm
traversal of 2,048 widely spaced regions but lost 12.43% on a
512-region traversal with a slightly longer stride. A root switch
still clears instruction dispatch. On this host all five variants
needed about 15–16 µs per switch with one load, including retranslation.

## Cold and warm traversals

Each loop follows a ring of 512 pointers in the upper 2 MiB of a 4 MiB
guest. The same addresses and physical frames have three different
Sv39 representations. The 1 GiB leaf starts at physical zero. Only the
2 MiB slice from `0x200000` through `0x3fffff` is used for data. Each load
provides the address of the next one. The shuffled ring uses a fixed
permutation. U runs in the low canonical half with the user bit set.
S runs in the high half on supervisor pages.

Median **ns per load** on the first sequential pass. The last column
counts rounds where the prototype beat the current shadow policy.

| Mode | Guest leaf | Shadow | Shadow 2 MiB | TLB64 | TLB256 | TLB1024 | Wins |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| U | 4 KiB | 374.41 | 375.00 | 62.89 | 64.65 | 61.13 | 6/11 |
| U | 2 MiB | 372.07 | 73.05 | 66.21 | 63.48 | 64.45 | 11/11 |
| U | 1 GiB | 363.87 | 60.35 | 63.09 | 60.74 | 59.57 | 11/11 |
| S | 4 KiB | 376.37 | 372.07 | 62.89 | 60.74 | 61.13 | 6/11 |
| S | 2 MiB | 368.75 | 59.96 | 61.13 | 58.98 | 60.55 | 11/11 |
| S | 1 GiB | 367.19 | 60.55 | 59.18 | 58.40 | 60.16 | 11/11 |

For U with a 2 MiB leaf the middle 50% of paired differences ranged
from −303.71 to −297.66 ns/load. Even with one fault the prototype
still trailed all three software TLB medians on that pass. On cold
shuffled reads it beat the current shadow policy in all 11 rounds for
each of the four superpage cases, reducing medians by 62.15–65.65%.

Warm U-mode sequential loads under a 2 MiB guest leaf took 5.66 ns on
shadow, 5.79 ns on the prototype and 6.58 ns on TLB1024. None of them
needed a refill. TLB64 and TLB256 refilled on every load and took
17.93 and 18.53 ns. Across all 18 warm 512-page ring comparisons the
middle half of the paired differences between shadow policies included
zero. Differences of that size do not support selecting a default.

### First writes

Each visit loads the next pointer and writes it to the adjacent word.
The denominator counts both accesses. One cold U-mode pass did the
following work.

| Guest leaf | Shadow refills | Prototype refills | Refills per software TLB | Shadow ns/access | Prototype ns/access | TLB1024 ns/access |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 4 KiB | 1,024 | 1,024 | 1,024 | 329.49 | 338.96 | 33.79 |
| 2 MiB | 513 | 2 | 513 | 196.09 | 31.74 | 30.86 |
| 1 GiB | 513 | 2 | 513 | 193.75 | 30.96 | 30.66 |

The first load sets the guest accessed bit. A clean writable PTE gives
the cache read access until the first store sets the dirty bit. With
4 KiB leaves all 512 stores need that upgrade. With one superpage
the first store dirties the shared leaf. The next 511 reads can cache
write permission immediately. The prototype also covers those addresses
with the first mapping. It needs just the initial read and its upgrade.

### Software TLB capacity

The sequential U-mode 4 KiB sweep includes each direct-mapped TLB's
capacity and the next page. At capacity every warm load hits. One
additional page causes two misses per pass as two VPNs share one slot.
The 1,024 and 1,025-page cases reuse 512 physical frames, storing each
alias's link in a separate word.

| TLB | Warm ns/load at capacity | Warm ns/load one page over | Shadow at capacity | Shadow one page over |
| --- | ---: | ---: | ---: | ---: |
| 64 | 4.67 | 5.39 | 3.96 | 4.00 |
| 256 | 6.29 | 6.40 | 5.76 | 5.50 |
| 1,024 | 6.28 | 6.38 | 5.78 | 5.71 |

## Sparse allocation and exhaustion

The supervisor loads one word in each visited 2 MiB region. Every
guest leaf maps the same 2 MiB of physical data. A stride of 512 pages
always reads the same word and uses only one TLB64 or TLB256 slot, or
two TLB1024 slots. A stride of 513 pages cycles through 512 physical
offsets and spreads VPNs across the software TLB. This also changes the
physical access pattern, so timing differences between strides cannot
be attributed solely to the software index.

Median **warm ns/load**. The last column compares the prototype with
the original shadow policy in the same round.

| Stride in pages | Regions | Shadow | Shadow 2 MiB | TLB64 | TLB256 | TLB1024 | Wins |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 512 | 512 | 11.13 | 6.05 | 19.97 | 18.48 | 18.90 | 11/11 |
| 512 | 1,024 | 15.96 | 6.09 | 18.49 | 18.46 | 18.49 | 11/11 |
| 512 | 2,043 | 48.03 | 6.04 | 18.48 | 18.49 | 19.90 | 11/11 |
| 512 | 2,048 | 49.00 | 6.10 | 18.45 | 18.46 | 18.57 | 11/11 |
| 513 | 512 | 5.39 | 6.06 | 18.71 | 18.61 | 5.41 | 1/11 |
| 513 | 1,024 | 7.20 | 5.61 | 18.82 | 18.60 | 5.44 | 9/11 |
| 513 | 2,043 | 12.70 | 6.55 | 18.53 | 18.41 | 19.12 | 11/11 |
| 513 | 2,048 | 13.36 | 6.51 | 18.71 | 18.52 | 19.16 | 11/11 |

At stride 512 the current shadow policy lost its lead over TLB1024
between 1,024 and 2,043 regions. No intermediate count was sampled.
The slowdown was already visible at 2,043 regions with **zero warm
refills**. At stride 513 the prototype cost 12.43% more at 512 regions
and saved 22.04% at 1,024. The paired middle halves were +0.48 to
+0.83 and −2.37 to −0.64 ns/load respectively.

The 8 MiB shadow pool contains 2,048 pages. At 2,043 regions both
strides use one PDPT, four directories and 2,043 leaf tables on the
current policy. The next region needs a checked direct access on every
pass. At 2,048 regions five such accesses per pass give 160 fallbacks
in 32 warm passes. The prototype needs five pool pages at stride 512
and six at stride 513, with no fallbacks. The allocated pool size stays
fixed.

Each new region still costs one x64 fault on the first pass. At stride
512 and 2,048 regions the prototype reduced the cold median from 340.58
to 233.15 ns/load. The three software TLBs took only 25.34–25.63 ns/load.

## Real address-space switches

Two roots map identical code and different read-only 2 MiB data leaves.
The same virtual address returns 43 under B and 17 under A. Each batch
alternates B and A 32 times. The matched controls write A every time,
execute a global `SFENCE.VMA` or read `satp` with no write intent. They
all use the same loop and check the final root and sum.

Median **µs per iteration**, including the indicated number of loads
from one address. The single-instruction row instead stops immediately
after the root write, before the next instruction fetch.

| Operation | Loads | Shadow | Shadow 2 MiB | TLB64 | TLB256 | TLB1024 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Single root change | 0 | 5.10 | 5.00 | 4.60 | 4.70 | 4.80 |
| Switch | 1 | 15.60 | 15.56 | 15.00 | 15.08 | 15.23 |
| Same-root write | 1 | 15.65 | 15.45 | 15.13 | 15.17 | 15.28 |
| Global fence | 1 | 15.69 | 15.59 | 15.05 | 15.07 | 15.36 |
| CSR read | 1 | 0.083 | 0.081 | 0.086 | 0.084 | 0.081 |
| Switch | 64 | 21.13 | 20.44 | 20.33 | 20.20 | 20.65 |
| Switch | 512 | 22.44 | 22.76 | 22.81 | 22.59 | 22.87 |

Every accepted `satp` write and global fence clears both data mappings
and instruction dispatch. The one-load batch needed 64 data refills,
191 host translations and 192 WHP returns. At 64 and 512 loads the
inner loop adds a translated entry and the counts rise to 255 translations
and 256 returns. The CSR read retained both caches and needed just the
terminal return. The middle half of the paired switch differences
between shadow policies spanned zero at every load count.

An empty WHP return alone took 3.6–3.7 µs. The single-change probe
includes one such return. The session amortizes the terminal return
across 64 iterations and includes the host translation work. Subtracting
the two figures would mix different timing boundaries.

## Method and reproduction

Run the comparison separately from other benchmarks on Windows x64
with WHP enabled. No guest images or disks are required.

```powershell
cargo run --locked --release -- bench rv64
```

The [runner](../../src/rv64/bench.rs) rotates all five variants by case
and round on the [same Ryzen 7 4800H](host.json). Each trial creates a
fresh partition and primes the [guest loops](../../src/rv64/bench/workload.rs)
outside the timer. Before the cold traversal a supervisor fence clears
the pilot mappings, the host restores the image including guest PTEs
and pretranslates the checked loop entries. Cold refers to guest data
translations. Warm retains them and visits at least 65,536 pages,
finishing a whole number of cycles. Both phases require one budget exit,
zero translations and zero cache flushes. Times include guest loop work.

The [walker](../../src/sv39.rs) passes the guest leaf size to the
[refill path](../../src/runtime/rv64.rs). Only the experimental policy
installs non-executable 2 MiB directory entries, and only for complete
aligned spans inside guest RAM. Bare accesses and individual 4 KiB guest
leaves keep 4 KiB mappings. A global data invalidation zeros the used
pool pages and reloads CR3. Software TLBs cache 4 KiB translations and
clear their own entries. The public RV64 runners keep their original
policies.

All 255 warm-ups and 2,805 measured trials passed the checks on guest
registers, privilege, CSRs, reservations, PC and all 4 MiB of RAM.
The runner also checks loop results, PTE updates and variant-specific
counter predictions outside the timed section. The independent RV64
interpreter ran every workload. WHP differential tests covered first
writes, permissions, remapping, capacity boundaries and switches.

The [5,060 samples](samples.csv) exclude warm-ups. Each row gives
elapsed host nanoseconds and an operation count. Divide to obtain
ns per indicated unit. Counters cover the timed phase. Pool usage is
the peak including the starting allocation, and `prior_code_bytes`
counts generated code before the timer. The [summary](summary.csv)
uses linearly interpolated quartiles of 11 rounds. Paired differences
subtract shadow within each round. A win requires strictly less time.
Percentage reductions compare medians. These synthetic probes do not
measure OS scheduling, disk I/O or application throughput.

Find the generated files under `target/misa-bench/rv64/`. Add `--quick`
for a three-round check of 26 cases under `quick/`. The full and quick
outputs use the same column definitions.

The separate regression run passed all 318 release tests including WHP,
all sixteen ELF examples, the three demos and the RV32 and ARM quick
benchmarks. Both Linux smoke and cross-process checkpoint suites passed,
along with all eleven Linux quick comparisons. The two managed disks
and three seed images kept their original SHA-256 digests.
