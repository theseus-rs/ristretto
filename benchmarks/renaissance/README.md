# Renaissance Suite (MIT) Benchmark Harness

Zero-vendor Python 3.11+ runner comparing Ristretto against OpenJDK C2/C1 across Java LTS 11, 17,
21, and 25 (Renaissance 0.16 requires JDK 11+) on modern JVM concurrency, Streams, lambda,
`invokedynamic`, and Scala/Akka workloads from **Renaissance**.

```sh
python3 benchmarks/renaissance/run_renaissance.py \
  --jdk "$JAVA_HOME" \
  --java-version 25 \
  --ristretto-java target/release/java \
  --repetitions 6 \
  --out-json target/renaissance.json \
  --out-bmf target/renaissance-bmf.json
```
