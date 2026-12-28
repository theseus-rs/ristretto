# Renaissance Suite (MIT) Benchmark Harness

Zero-vendor Python 3.11+ runner comparing Ristretto against OpenJDK C2/C1 across Java LTS 11, 17,
21, and 25 (Renaissance 0.16 requires JDK 11+) on modern JVM concurrency, Streams, lambda,
`invokedynamic`, and Scala/Akka workloads from **Renaissance**.

Results report an independent **Renaissance geometric mean** (`% of OpenJDK C2`), whole-process
peak RSS, and deterministic Okabe-Ito SVG charts rather than pooling into the AWFY + SciMark 2.0
compute geomean in [`benchmarks/standard/`](../standard/README.md).

```sh
python3 benchmarks/renaissance/run_renaissance.py \
  --jdk "$JAVA_HOME" \
  --java-version 25 \
  --ristretto-java target/release/java \
  --runtimes ristretto-jit openjdk-c2 openjdk-c1 \
  --repetitions 6 --repeats 3 \
  --out-json target/renaissance.json \
  --out-bmf target/renaissance-bmf.json \
  --graphs-dir target/renaissance-graphs \
  --out-md target/renaissance.md
```

To render a side-by-side **Per-Suite Geometric Mean Overview** chart alongside AWFY + SciMark 2.0
and DaCapo (without collapsing suites into one pooled geomean):

```sh
python3 benchmarks/plot_app_suites.py \
  --standard benchmarks/standard/results/native_results.json \
  --dacapo target/dacapo.json \
  --renaissance target/renaissance.json \
  --output target/app-graphs
```
