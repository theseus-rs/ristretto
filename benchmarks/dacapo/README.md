# DaCapo 23.11 Chopin Benchmark Harness

Zero-vendor Python 3.11+ runner comparing Ristretto against OpenJDK C2/C1 across Java LTS 11, 17,
21, and 25 (DaCapo Chopin requires JDK 11+) on real-world Java applications from **DaCapo 23.11
Chopin** (Apache-2.0).

```sh
python3 benchmarks/dacapo/run_dacapo.py \
  --jdk "$JAVA_HOME" \
  --java-version 25 \
  --ristretto-java target/release/java \
  --size default --iterations 5 \
  --out-json target/dacapo.json \
  --out-bmf target/dacapo-bmf.json
```
