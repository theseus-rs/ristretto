# Ristretto Conformance Suite (Java 8, 11, 17, 21, 25)

The conformance suite tracks executable, specification-anchored verification of Ristretto against
the Java Virtual Machine Specification (JVMS), Java Language Specification (JLS), and core Java SE
APIs across all supported LTS releases (**Java 8, 11, 17, 21, and 25**).

## Layout & 1:1 Convention

Catalogs under `docs/conformance/` mirror test suites under `tests/conformance/` 1:1:

**JVMS Layer (`jvms/`)**
- `docs/conformance/jvms/ch1_intro.toml` ↔ `tests/conformance/jvms/ch1_intro/`
- `docs/conformance/jvms/ch2_structure.toml` ↔ `tests/conformance/jvms/ch2_structure/`
- `docs/conformance/jvms/ch3_compiling.toml` ↔ `tests/conformance/jvms/ch3_compiling/`
- `docs/conformance/jvms/ch4_class_file.toml` ↔ `tests/conformance/jvms/ch4_class_file/`
- `docs/conformance/jvms/ch5_linking.toml` ↔ `tests/conformance/jvms/ch5_linking/`
- `docs/conformance/jvms/ch6_instructions.toml` ↔ `tests/conformance/jvms/ch6_instructions/`
- `docs/conformance/jvms/ch7_opcodes.toml` ↔ `tests/conformance/jvms/ch7_opcodes/`
- `docs/conformance/jvms/jit_runtime.toml` ↔ `tests/conformance/jvms/jit_runtime/`

**JLS Layer (`jls/`)**
- `docs/conformance/jls/execution.toml` ↔ `tests/conformance/jls/execution/`
- `docs/conformance/jls/expressions_statements.toml` ↔ `tests/conformance/jls/expressions_statements/`
- `docs/conformance/jls/finalization.toml` ↔ `tests/conformance/jls/finalization/`
- `docs/conformance/jls/jmm.toml` ↔ `tests/conformance/jls/jmm/`
- `docs/conformance/jls/types_generics.toml` ↔ `tests/conformance/jls/types_generics/`
- `docs/conformance/jls/lambdas_methods.toml` ↔ `tests/conformance/jls/lambdas_methods/`
- `docs/conformance/jls/modern_features.toml` ↔ `tests/conformance/jls/modern_features/`

**Compiler Clean-Room JLS/JVMS Layer (`compiler/`)**
- `docs/conformance/compiler/lexical_and_syntax.toml` ↔ `tests/conformance/compiler/lexical_and_syntax/`
- `docs/conformance/compiler/types_and_generics.toml` ↔ `tests/conformance/compiler/types_and_generics/`
- `docs/conformance/compiler/names_and_modules.toml` ↔ `tests/conformance/compiler/names_and_modules/`
- `docs/conformance/compiler/classes_interfaces_hierarchy.toml` ↔ `tests/conformance/compiler/classes_interfaces_hierarchy/`
- `docs/conformance/compiler/expressions_and_overloads.toml` ↔ `tests/conformance/compiler/expressions_and_overloads/`
- `docs/conformance/compiler/flow_and_exceptions.toml` ↔ `tests/conformance/compiler/flow_and_exceptions/`
- `docs/conformance/compiler/binary_compat_and_abi.toml` ↔ `tests/conformance/compiler/binary_compat_and_abi/`

**Core SE API Layer (`api/`)**
- `docs/conformance/api/lang/runtime.toml` ↔ `tests/conformance/api/lang/runtime/`
- `docs/conformance/api/lang/object_wrappers.toml` ↔ `tests/conformance/api/lang/object_wrappers/`
- `docs/conformance/api/lang/references.toml` ↔ `tests/conformance/api/lang/references/`
- `docs/conformance/api/lang/classfile.toml` ↔ `tests/conformance/api/lang/classfile/`
- `docs/conformance/api/math/bignum.toml` ↔ `tests/conformance/api/math/bignum/`
- `docs/conformance/api/util/collections.toml` ↔ `tests/conformance/api/util/collections/`
- `docs/conformance/api/util/streams.toml` ↔ `tests/conformance/api/util/streams/`
- `docs/conformance/api/util/time.toml` ↔ `tests/conformance/api/util/time/`
- `docs/conformance/api/util/regex_text.toml` ↔ `tests/conformance/api/util/regex_text/`
- `docs/conformance/api/util/zip_jar.toml` ↔ `tests/conformance/api/util/zip_jar/`
- `docs/conformance/api/util/prefs_misc.toml` ↔ `tests/conformance/api/util/prefs_misc/`
- `docs/conformance/api/concurrent/concurrency.toml` ↔ `tests/conformance/api/concurrent/concurrency/`
- `docs/conformance/api/invoke/varhandle.toml` ↔ `tests/conformance/api/invoke/varhandle/`
- `docs/conformance/api/invoke/methodhandle.toml` ↔ `tests/conformance/api/invoke/methodhandle/`
- `docs/conformance/api/reflect/reflection.toml` ↔ `tests/conformance/api/reflect/reflection/`
- `docs/conformance/api/foreign/ffm.toml` ↔ `tests/conformance/api/foreign/ffm/`
- `docs/conformance/api/vector/vector.toml` ↔ `tests/conformance/api/vector/vector/`
- `docs/conformance/api/io_net_security/intrinsics.toml` ↔ `tests/conformance/api/io_net_security/intrinsics/`
- `docs/conformance/api/io_net_security/io_nio.toml` ↔ `tests/conformance/api/io_net_security/io_nio/`
- `docs/conformance/api/io_net_security/serialization.toml` ↔ `tests/conformance/api/io_net_security/serialization/`
- `docs/conformance/api/io_net_security/charsets.toml` ↔ `tests/conformance/api/io_net_security/charsets/`
- `docs/conformance/api/io_net_security/net.toml` ↔ `tests/conformance/api/io_net_security/net/`
- `docs/conformance/api/io_net_security/security_crypto.toml` ↔ `tests/conformance/api/io_net_security/security_crypto/`
- `docs/conformance/api/io_net_security/security_manager.toml` ↔ `tests/conformance/api/io_net_security/security_manager/`

**Standard Modules, Desktop, Native & JPMS (`api/modules/`)**
- `docs/conformance/api/modules/beans.toml` ↔ `tests/conformance/api/modules/beans/`
- `docs/conformance/api/modules/compiler.toml` ↔ `tests/conformance/api/modules/compiler/`
- `docs/conformance/api/modules/desktop.toml` ↔ `tests/conformance/api/modules/desktop/`
- `docs/conformance/api/modules/http_client.toml` ↔ `tests/conformance/api/modules/http_client/`
- `docs/conformance/api/modules/instrument.toml` ↔ `tests/conformance/api/modules/instrument/`
- `docs/conformance/api/modules/jfr.toml` ↔ `tests/conformance/api/modules/jfr/`
- `docs/conformance/api/modules/jpms.toml` ↔ `tests/conformance/api/modules/jpms/`
- `docs/conformance/api/modules/logging.toml` ↔ `tests/conformance/api/modules/logging/`
- `docs/conformance/api/modules/management.toml` ↔ `tests/conformance/api/modules/management/`
- `docs/conformance/api/modules/naming.toml` ↔ `tests/conformance/api/modules/naming/`
- `docs/conformance/api/modules/rmi.toml` ↔ `tests/conformance/api/modules/rmi/`
- `docs/conformance/api/modules/scripting.toml` ↔ `tests/conformance/api/modules/scripting/`
- `docs/conformance/api/modules/sound.toml` ↔ `tests/conformance/api/modules/sound/`
- `docs/conformance/api/modules/sql.toml` ↔ `tests/conformance/api/modules/sql/`
- `docs/conformance/api/modules/xml.toml` ↔ `tests/conformance/api/modules/xml/`

**JNI Layer (`jni/`)**
- `docs/conformance/jni/lifecycle_and_linking.toml` ↔ `tests/conformance/jni/lifecycle_and_linking/`
- `docs/conformance/jni/classes_and_objects.toml` ↔ `tests/conformance/jni/classes_and_objects/`
- `docs/conformance/jni/fields_and_methods.toml` ↔ `tests/conformance/jni/fields_and_methods/`
- `docs/conformance/jni/strings_and_arrays.toml` ↔ `tests/conformance/jni/strings_and_arrays/`
- `docs/conformance/jni/references_exceptions_monitors.toml` ↔ `tests/conformance/jni/references_exceptions_monitors/`

**JDK CLI Tools Layer (`tools/`)**
- `docs/conformance/tools/appletviewer.toml` ↔ `tests/conformance/tools/appletviewer/`
- `docs/conformance/tools/jar.toml` ↔ `tests/conformance/tools/jar/`
- `docs/conformance/tools/jarsigner.toml` ↔ `tests/conformance/tools/jarsigner/`
- `docs/conformance/tools/java.toml` ↔ `tests/conformance/tools/java/`
- `docs/conformance/tools/javac.toml` ↔ `tests/conformance/tools/javac/`
- `docs/conformance/tools/javadoc.toml` ↔ `tests/conformance/tools/javadoc/`
- `docs/conformance/tools/javap.toml` ↔ `tests/conformance/tools/javap/`
- `docs/conformance/tools/javaws.toml` ↔ `tests/conformance/tools/javaws/`
- `docs/conformance/tools/jdb.toml` ↔ `tests/conformance/tools/jdb/`
- `docs/conformance/tools/jdeprscan.toml` ↔ `tests/conformance/tools/jdeprscan/`
- `docs/conformance/tools/jdeps.toml` ↔ `tests/conformance/tools/jdeps/`
- `docs/conformance/tools/jfr.toml` ↔ `tests/conformance/tools/jfr/`
- `docs/conformance/tools/jimage.toml` ↔ `tests/conformance/tools/jimage/`
- `docs/conformance/tools/jlink.toml` ↔ `tests/conformance/tools/jlink/`
- `docs/conformance/tools/jmod.toml` ↔ `tests/conformance/tools/jmod/`
- `docs/conformance/tools/jnativescan.toml` ↔ `tests/conformance/tools/jnativescan/`
- `docs/conformance/tools/jshell.toml` ↔ `tests/conformance/tools/jshell/`
- `docs/conformance/tools/keytool.toml` ↔ `tests/conformance/tools/keytool/`
- `docs/conformance/tools/serialver.toml` ↔ `tests/conformance/tools/serialver/`

Key architectural rules enforced by [matrix.py](matrix.py) and `ristretto_vm/tests/conformance.rs`:

1. **Single source of truth**: Every catalog (`version = 2`) declares its `suite`, `id_prefix`,
   applicable `java` versions (`$all`, `$jdk11_plus`, `$jdk17_plus`, `$jdk21_plus`, `$jdk25`),
   optional compilation/runtime settings (`release`, `javac_args`, `jvm_args`, `main_module`,
   `system_properties`, `test_arguments`, `os`, `oracle`, `match_engine`, `isolated`, `contended`,
   `headful`, `skip_compile`, `native_libs`, `tool`, `tool_args`, `tool_stdin`, `pipeline`,
   `stdin`, `timeout_secs`),
   and scoped `[[case.xfail]]` entries. Supported `jvm_args` include `--finalization=enabled|disabled`
   (JEP 421), assertion flags (`-ea`, `-da`, `-esa`, `-dsa`, `-enableassertions`, `-disableassertions`,
   `-enablesystemassertions`, `-disablesystemassertions`), `-D` properties, JPMS flags
   (`--add-opens`, `--add-exports`, `--add-reads`, `--add-modules`, `--limit-modules`), and JEP 472
   native access flags (`--enable-native-access`, `--illegal-native-access`). No
   per-directory `runtime.properties` files are used.
2. **Strict 1:1 directory per requirement ID**: Every implemented `[[case]]` maps deterministically
   from its `id` (stripping `id_prefix`, normalizing `.`/`-` to `_`, lowercasing, prefixing `s` if
   starting with a digit) to `<suite>/<dir>/Test.java` (with optional sibling `.java` and `.c`
   native library files compiled together), to `<suite>/<dir>/modules/*/module-info.java` for JPMS
   named-module cases declaring `main_module`, or to `<suite>/<dir>/` for CLI tool cases declaring
   `tool`. Every catalog enforces `inventory = true`.
3. **Shared Java 8+ bytecode support**: `tests/conformance/support/` provides zero-dependency
   `support.ClassBuilder`, `support.CodeBuilder`, `support.MemoryLoader`, and `support.Checks`
   compiled once per JDK so bytecode/class-file/linking tests run uniformly on Java 8–25. Optional
   suite-local helpers live under `<suite>/_support/`.
4. **Dual-mode differential oracle**: By default (`oracle = "differential"`), `conformance.rs`
   compares exit code and stdout against the matching OpenJDK release for both interpreter (`int`)
   and JIT (`jit`). Cases may opt into `oracle = "exit_code"` (matching non-zero exit codes),
   `oracle = "spec"` (self-checking invariants), or `match_engine = true` (passing `-Xint` to
   reference OpenJDK when evaluating the `int` engine).
5. **Self-hosting `ristretto_javac` mode (`CONFORMANCE_JAVAC=ristretto`)**: Compiles the entire
   conformance suite with Ristretto's own `javac` (`--backend=ristretto`) into a separate artifact
   tree and executes the resulting `.class` files on **both** reference OpenJDK and Ristretto VM
   engines (`int` / `jit`), verifying bytecode parity against the OpenJDK-compiled oracle.
6. **Wasm JIT differential parity**: `ristretto_vm/tests/wasm_jit.rs`
   (`wasmtime_conformance_jit_and_protected_suite`) runs all non-contended `jvms/jit_runtime` cases
   through the Wasm JIT backend and asserts three-way parity against both the Wasm interpreter
   (`--interpreted`) and reference OpenJDK.
7. **Scoped `xfail` with automatic `xpass` failure**: Known Ristretto VM/JIT/CLI gaps are declared with
   `[[case.xfail]]` scoped by `java` and `engine` (`int`, `jit`, `cli`, or `all`) plus a `reason`. When a
   fix resolves an `xfail`, the harness fails with `xpass` so stale entries are removed.
8. **Native C libraries, headful desktop, and CLI tools / pipelines**: Cases with `native_libs = ["...c"]`
   compile platform shared libraries with JDK JNI headers and expose them via `-Djava.library.path`.
   Cases with `headful = true` run when a graphical display (or virtual Xvfb framebuffer) is present
   and record `skip` otherwise. Cases under `docs/conformance/tools/` declare `tool` (and optional
   `[[case.pipeline]]` multi-step pipelines such as `javac → jar → jarsigner → java` and
   `jmod → jlink → jimage`) to test Ristretto CLI binaries differentially against OpenJDK tools.

## Validate & Run

```sh
# Validate all v2 catalogs, 1:1 inventory, evidence anchors, and enumerations
python3 docs/conformance/matrix.py

# Print per-suite, per-JDK Markdown scorecard (without or with execution results)
python3 docs/conformance/matrix.py --scorecard
python3 docs/conformance/matrix.py --scorecard --results target/conformance/results.json

# Run the conformance harness (filterable by suite, JDK, engine, regex, or shard)
CONFORMANCE_SUITE='jvms/ch5_linking' CONFORMANCE_JAVA='8,11,17,21,25' \
  cargo test --profile release-tests -p ristretto_vm --test conformance \
  -- --exact conformance_tests --nocapture

# Self-hosting mode: compile conformance fixtures with ristretto_javac and run on OpenJDK + Ristretto
CONFORMANCE_JAVAC='ristretto' CONFORMANCE_ENGINE='vm' CONFORMANCE_JAVA='25' \
  cargo test --profile release-tests -p ristretto_vm --test conformance \
  -- --exact conformance_tests --nocapture

# Wasm JIT differential parity (Wasm JIT vs Wasm interpreter vs OpenJDK)
cargo test --profile release-tests -p ristretto_vm --test wasm_jit \
  wasmtime_conformance_jit_and_protected_suite -- --exact --nocapture

# Export expanded TSV or failures from JSON report(s)
python3 docs/conformance/matrix.py --tsv --results target/conformance/results.json > target/conformance/matrix.tsv
python3 docs/conformance/matrix.py --failures --results target/conformance/results.json > target/conformance/failures.tsv
```
