# Ristretto Application & Subsystem Performance Benchmarks

Real-world application suites (**DaCapo 23.11 Chopin**, **Renaissance 0.16**) and Java LTS subsystem microbenchmarks (**JMH 1.37**) comparing **Ristretto** against **OpenJDK**.

Each suite reports its own independent geometric mean (and JMH reports per-category geometric means only) rather than pooling heterogeneous workloads into the AWFY + SciMark 2.0 compute geomean.

## Per-Suite Geometric Mean Overview

![Per-Suite Geometric Mean Overview](results/graphs/suite_overview.svg)

---

## DaCapo Chopin (`23.11-MR2-chopin`)

Java `25` • Heap `1024 MiB` • Size `small` • Iterations `5` • Forks `3` • CPU `Intel(R) Core(TM) i9-14900`

![DaCapo Chopin Normalized vs OpenJDK 25 C2](results/graphs/dacapo_normalized_vs_c2.svg)

| Workload | Ristretto JIT (ms) | OpenJDK 25 C2 (ms) | OpenJDK 25 C1 (ms) | Ristretto vs C2 | Slowdown vs C2 | Ristretto RSS |
|---|---:|---:|---:|---:|---:|---:|
| `avrora` | **2,609.0** | 356.00 | 422.00 | **13.7%** | 7.33× | 743.3 MiB |
| `batik` | **410.00** | 116.00 | 100.00 | **28.3%** | 3.53× | 900.2 MiB |
| `fop` | **171.00** | 31.00 | 22.00 | **18.1%** | 5.52× | 909.4 MiB |
| `h2` | **234.00** | 24.00 | 32.00 | **10.3%** | 9.75× | 1650.8 MiB |
| `luindex` | **5,046.0** | 221.00 | 387.00 | **4.4%** | 22.83× | 1009.5 MiB |
| `lusearch` | **8,877.0** | 19.00 | 34.00 | **0.21%** | 467.21× | 1002.9 MiB |
| `pmd` | **376.00** | 30.00 | 34.00 | **8.0%** | 12.53× | 813.2 MiB |
| `xalan` | **576.00** | 17.00 | 22.00 | **3.0%** | 33.88× | 914.5 MiB |
| `zxing` | **189.00** | 47.00 | 59.00 | **24.9%** | 4.02× | 1191.0 MiB |
| **DaCapo Chopin Geomean (9/9)** | — | — | 82.6% | **7.0%** | 14.35× | 914.5 MiB |

![DaCapo Chopin Peak RSS Memory](results/graphs/dacapo_memory_peak_rss.svg)

---

## Renaissance (`0.16.0`)

Java `25` • Heap `1024 MiB` • Repetitions `4` • Forks `1` • CPU `Intel(R) Core(TM) i9-14900`

![Renaissance Normalized vs OpenJDK 25 C2](results/graphs/renaissance_normalized_vs_c2.svg)

| Workload | Ristretto JIT (ms) | OpenJDK 25 C2 (ms) | OpenJDK 25 C1 (ms) | Ristretto vs C2 | Slowdown vs C2 | Ristretto RSS |
|---|---:|---:|---:|---:|---:|---:|
| `fj-kmeans` | **66,656.4** | 909.38 | 1,270.6 | **1.4%** | 73.30× | 1784.8 MiB |
| `future-genetic` | **49,815.5** | 1,190.7 | 6,583.5 | **2.4%** | 41.84× | 1471.7 MiB |
| `mnemonics` | **74,092.3** | 1,178.5 | 4,843.1 | **1.6%** | 62.87× | 1346.8 MiB |
| `par-mnemonics` | **67,717.2** | 933.35 | 3,881.6 | **1.4%** | 72.55× | 1478.9 MiB |
| `scala-kmeans` | **871.83** | 73.68 | 515.87 | **8.4%** | 11.83× | 1095.6 MiB |
| `scala-doku` | **12,606.8** | 1,153.0 | 3,902.4 | **9.2%** | 10.93× | 1558.4 MiB |
| `dotty` | **7,869.2** | 678.71 | 837.08 | **8.6%** | 11.59× | 2775.7 MiB |
| **Renaissance Geomean (7/7)** | — | — | 30.7% | **3.4%** | 29.85× | 1478.9 MiB |

![Renaissance Peak RSS Memory](results/graphs/renaissance_memory_peak_rss.svg)

---
