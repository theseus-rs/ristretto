# External JVM Functional Test Suites

Zero-vendor Python 3.11+ harnesses for battle-testing Ristretto against industry-standard external
JVM test suites across all supported Java LTS releases (`8`, `11`, `17`, `21`, `25`) without
committing third-party archives or GPL test sources into the repository.

- **`jcstress/run_jcstress.py`** — OpenJDK `jcstress` Java Memory Model litmus stress tests
  (`volatiles`, `dekker`, `iriw`, `varhandles` [11+], `finals`, `tearing`, `locks`, `atomics`)
  across Java 8/11/17/21/25 on `x86_64` and `aarch64` (`--java-version`).
- **`jsr166/run_jsr166_tck.py`** — OpenJDK JSR-166 (`java.util.concurrent`) standalone TCK
  (~2,000+ tests) fetched from the matching `jdk{8,11,17,21,25}u` tree and executed on Ristretto
  (`jit` and `int`).
- **`jtreg/run_jtreg_subset.py`** — Curated OpenJDK `jtreg` subsets across Java 8/11/17/21/25
  (`javac-core`, `hotspot-runtime`, `hotspot-compiler`, `virtual-threads` [21+], `ffm-foreign`
  [21+]) declared in [`jtreg/subsets.json`](jtreg/subsets.json).
- **`oss_runtime/run_oss_suites.py`** — Real-world OSS Maven/JUnit test suites (`slf4j-api`,
  `gson` [17+], `commons-lang`, `jackson-core`, `jackson-databind`, `byte-buddy-dep`,
  `guava-base` [11+], `netty-buffer`, `clojure-core`) executed **on Ristretto's `java` runtime**
  (`-Djvm=...`, `--java-version`).

## Unit Tests

```sh
python3 -B -m unittest discover -s tests/external -p 'test_*.py'
```
