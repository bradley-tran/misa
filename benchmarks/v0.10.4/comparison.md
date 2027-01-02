# NetBSD translation cache

Median milliseconds over 11 measured rounds. One checked warm-up round is excluded. Paired differences are candidate minus control within a round. Reductions compare medians.

| Phase | Backend | Classic | Large | Reuse | Reduction from classic | Reduction from large |
|---|---|---:|---:|---:|---:|---:|
| boot | shadow | 7599.915 | 7431.848 | 905.720 | 88.08% | 87.81% |
| boot | tlb64 | 7827.016 | 7589.895 | 941.043 | 87.98% | 87.60% |
| boot | tlb256 | 7818.021 | 7575.821 | 927.759 | 88.13% | 87.75% |
| boot | tlb1024 | 7813.918 | 7577.697 | 935.963 | 88.02% | 87.65% |
| memory | shadow | 53.336 | 52.658 | 31.916 | 40.16% | 39.39% |
| memory | tlb64 | 83.153 | 82.302 | 59.847 | 28.03% | 27.28% |
| memory | tlb256 | 83.178 | 82.177 | 60.398 | 27.39% | 26.50% |
| memory | tlb1024 | 83.452 | 81.950 | 60.026 | 28.07% | 26.75% |

Reuse met both boot targets on all four backends. Enable reuse for NetBSD disk sessions.
