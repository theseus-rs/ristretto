# DaCapo 23.11 Chopin Benchmark Harness

Zero-vendor Python 3.11+ runner comparing Ristretto against OpenJDK C2/C1 across Java LTS 11, 17,
21, and 25 (DaCapo Chopin requires JDK 11+) on real-world Java applications from **DaCapo 23.11
Chopin** (Apache-2.0).

Results report an independent **DaCapo geometric mean** (`% of OpenJDK C2`), whole-process peak
RSS, and deterministic Okabe-Ito SVG charts rather than pooling into the AWFY + SciMark 2.0 compute
geomean in [`benchmarks/standard/`](../standard/README.md).

```sh
python3 benchmarks/dacapo/run_dacapo.py \
  --jdk "$JAVA_HOME" \
  --java-version 25 \
  --ristretto-java target/release/java \
  --runtimes ristretto-jit openjdk-c2 openjdk-c1 \
  --size default --iterations 5 --repeats 3 \
  --out-json target/dacapo.json \
  --out-bmf target/dacapo-bmf.json \
  --graphs-dir target/dacapo-graphs \
  --out-md target/dacapo.md
```

To render a side-by-side **Per-Suite Geometric Mean Overview** chart alongside AWFY + SciMark 2.0
and Renaissance (without collapsing suites into one pooled geomean):

```sh
python3 benchmarks/plot_app_suites.py \
  --standard benchmarks/standard/results/native_results.json \
  --dacapo target/dacapo.json \
  --renaissance target/renaissance.json \
  --output target/app-graphs
```
