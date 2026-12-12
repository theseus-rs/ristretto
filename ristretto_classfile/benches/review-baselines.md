# Classfile review benchmarks

`review_baselines` exercises public APIs with deterministic fixtures. It creates and validates each
fixture outside the timed loops. An invalid fixture stops the benchmark before timing begins.

Run the same benchmark source and toolchain at both revisions.

```sh
cargo bench -p ristretto_classfile --bench review_baselines -- \
  --save-baseline before --sample-size 50 --warm-up-time 3 --measurement-time 5
cargo bench -p ristretto_classfile --bench review_baselines -- \
  --baseline before --sample-size 50 --warm-up-time 3 --measurement-time 5
```

To compare independent branches before this benchmark is merged, use a temporary external Cargo
project with `ristretto_classfile` as a path dependency and `criterion = "0.8.2"`. Copy
`review_baselines.rs` into its `benches` directory and register it as a benchmark with
`harness = false`. Change only the classfile dependency path between runs. This leaves the
implementation branches independent of the benchmark commit.

| Workload                     | Fixture and timed operation                                           |
|------------------------------|-----------------------------------------------------------------------|
| parse-borrowed / parse-owned | Parse a class with 32 methods and 8 constant loads each               |
| serialize                    | Serialize that class into a new output buffer                         |
| cache-hit                    | Verify that class with a populated verification cache                 |
| verify-code                  | Infer types for 128 constant loads and pops                           |
| verify-handlers              | Verify 128 load/pop pairs, a catch-all frame and 64 local slots       |
| verify-fallback              | Verify modern branches with no stack map and permissive fallback      |
| compute-stack-map/same       | Rebuild a conditional branch's `SameFrame` per method                 |
| compute-stack-map/object     | Encode a `java/lang/Object` reference at pool index 4 per method      |
| compute-stack-map/early      | Encode an early `java/lang/String` reference (`javac` layout)         |
| compute-stack-map/late       | Encode a `java/lang/String` reference at the end of the pool          |
| compute-stack-map/missing    | Add `java/lang/String` once and reuse it in subsequent methods        |
| compute-stack-maps/early     | Batch-generate tables for 500 tableless methods with an early class   |
| compute-stack-maps/late      | Batch-generate tables for 500 tableless methods with a late class     |
| compute-stack-maps/missing   | Batch-generate tables for 500 tableless methods adding missing class  |
| signature                    | Validate a method signature with nested types and a type variable     |
| string-owned                 | Convert an owned ASCII and BMP Unicode string, excluding cloning      |
| format-ascii / format-mutf8  | Format ASCII alone or with modified NUL and non-BMP characters        |

Each `compute-stack-map` and `compute-stack-maps` iteration builds one frame in each of 500
methods. The benchmark ID includes the aligned starting constant pool size (`509`, `5509`,
`20509`). Cloning the fixture is outside the timed region.

The verification context covers only the fixture's Object and Throwable relationships. These
microbenchmarks exclude end-to-end VM loading. Run comparisons on an otherwise idle machine, repeat
small effects, and report confidence intervals. Allocation counts and retained cache memory require
a separate allocator profile.
