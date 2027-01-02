# NetBSD boot and memory

Median milliseconds over 11 measured rounds. One checked warm-up round is excluded. Paired differences in the CSV are backend time minus shadow time within each round. Negative differences favor the backend.

| Phase | Shadow | TLB64 | TLB256 | TLB1024 |
|---|---:|---:|---:|---:|
| boot | 7511.942 | 7707.961 | 7690.607 | 7693.212 |
| memory | 52.896 | 83.219 | 82.834 | 83.025 |
