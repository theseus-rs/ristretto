# Ristretto JMH Subsystem Benchmark Suite

Self-contained Maven + JMH 1.37 benchmark suite comparing Ristretto against OpenJDK across all
supported Java LTS releases (`8`, `11`, `17`, `21`, `25`) via Maven profiles (`-Pjava8`..`-Pjava25`):

- `RuntimePrimitivesBench` (Java 8+) — `MethodHandle.invokeExact`, `SwitchPoint`, reflection,
  Streams, `BigInteger.modPow`, regex, UTF-8 transcoding.
- `VarHandleBench` (Java 11+) — `VarHandle` acquire/release and CAS memory ordering.
- `IoCryptoHttpBench` (Java 11+) — SHA-256, AES-256-GCM, GZIP, `FileChannel`, loopback `HttpServer` + `HttpClient`.
- `VectorApiBench` (Java 17+) — `jdk.incubator.vector` `FloatVector` FMA dot-product & SAXPY vs. scalar loops.
- `ConcurrencyVirtualThreadsBench` (Java 21+) — uncontended & contended `synchronized`, `ReentrantLock`,
  `ConcurrentHashMap`, `ForkJoinPool`, and Virtual Thread fanout/join.
- `FfiAndMemoryBench` (Java 25) — FFM `Linker` downcall (`strlen`), `MemorySegment.copy`, direct/heap `ByteBuffer`.

Results are grouped by subsystem category with **per-category geometric means only** (deliberately
omitting a cross-version pooled overall geomean, because the active benchmark categories vary by
Java LTS version and mix native-bound APIs with JIT loops).

```sh
python3 benchmarks/jmh/run_jmh.py \
  --jdk "$JAVA_HOME" \
  --java-version 25 \
  --ristretto-java target/release/java \
  --out-json target/jmh.json \
  --out-bmf target/jmh-bmf.json \
  --graphs-dir target/jmh-graphs \
  --out-md target/jmh.md
```
