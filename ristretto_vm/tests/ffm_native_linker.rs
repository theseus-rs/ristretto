//! End-to-end integration tests for Ristretto's FFM native linker, `FallbackLinker` (`LibFallback`),
//! HFA & large indirect-return struct ABIs, foreign OS thread upcalls, and JDK 17 incubating
//! `jdk.incubator.foreign.CLinker`.

// Match the VM's trait solver depth for Send checks on nested futures.
#![recursion_limit = "256"]
#![cfg(all(
    not(target_family = "wasm"),
    any(target_arch = "aarch64", target_arch = "x86_64"),
    any(target_os = "macos", target_os = "linux", target_os = "windows")
))]
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions in Result-returning tests"
)]

mod common;

use ristretto_classloader::{JAVA_17_VERSION, JAVA_25_VERSION, Value};
use ristretto_vm::{ClassPath, ConfigurationBuilder, Result, VM};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Default)]
struct SharedBuffer(Arc<Mutex<Vec<u8>>>);

impl SharedBuffer {
    fn into_string(self) -> String {
        let bytes = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        String::from_utf8_lossy(&bytes).replace("\r\n", "\n")
    }
}

impl Write for SharedBuffer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .map_err(|err| std::io::Error::other(err.to_string()))?
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct Vec4d {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct Big4 {
    a: i64,
    b: i64,
    c: i64,
    d: i64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MixedPair {
    amount: f64,
    tag: i64,
}

extern "C" fn native_call_mixed_upcall(
    callback: extern "C" fn(MixedPair) -> MixedPair,
    input: MixedPair,
) -> MixedPair {
    let value = callback(input);
    MixedPair {
        amount: value.amount + 0.5,
        tag: value.tag - 7,
    }
}

extern "C" fn native_vec4d_add(x: Vec4d, y: Vec4d) -> Vec4d {
    Vec4d {
        a: x.a + y.a,
        b: x.b + y.b,
        c: x.c + y.c,
        d: x.d + y.d,
    }
}

extern "C" fn native_big4_transform(x: Big4, scale: i64) -> Big4 {
    Big4 {
        a: x.a * scale,
        b: x.b * scale + 1,
        c: x.c * scale + 2,
        d: x.d * scale + 3,
    }
}

extern "C" fn native_call_vec4d_upcall(
    cb: extern "C" fn(Vec4d, f64) -> Vec4d,
    input: Vec4d,
    factor: f64,
) -> Vec4d {
    cb(input, factor)
}

extern "C" fn native_call_spilled_vectors(
    callback: extern "C" fn(Vec4d, Vec4d, Vec4d, f32, f64) -> f64,
) -> f64 {
    callback(
        Vec4d {
            a: 1.0,
            b: 2.0,
            c: 3.0,
            d: 4.0,
        },
        Vec4d {
            a: 5.0,
            b: 6.0,
            c: 7.0,
            d: 8.0,
        },
        Vec4d {
            a: 9.0,
            b: 10.0,
            c: 11.0,
            d: 12.0,
        },
        -3.5,
        7.25,
    )
}

extern "C" fn native_call_on_foreign_thread(
    cb: extern "C" fn(i64, i64) -> i64,
    lhs: i64,
    rhs: i64,
) -> i64 {
    std::thread::spawn(move || cb(lhs, rhs))
        .join()
        .unwrap_or(i64::MIN)
}

fn compile_java_source(
    java_version: &str,
    test_name: &str,
    java_source: &str,
    extra_javac_args: &[String],
) -> Result<PathBuf> {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../target/ffm-integration-fixtures")
        .join(test_name);
    let src_dir = base.join("src");
    let cls_dir = base.join("classes");
    std::fs::create_dir_all(&src_dir)?;
    std::fs::create_dir_all(&cls_dir)?;
    let java_file = src_dir.join("Test.java");
    std::fs::write(&java_file, java_source)?;
    let home = common::java::home(java_version)?;
    let output = common::java::compile_sources_with_args(
        &home,
        &src_dir,
        &cls_dir,
        &[java_file],
        &[],
        extra_javac_args,
        None,
        false,
        Duration::from_secs(30),
    )?;
    assert_eq!(
        output.exit_code,
        Some(0),
        "javac failed for {test_name}:\nstdout: {}\nstderr: {}",
        output.stdout,
        output.stderr
    );
    Ok(cls_dir)
}

const FALLBACK_LINKER_SOURCE: &str = r#"
import java.lang.foreign.*;
import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;
import java.lang.invoke.VarHandle;
import java.nio.charset.StandardCharsets;

public class Test {
    private static int compareInts(MemorySegment a, MemorySegment b) {
        int va = a.reinterpret(4).get(ValueLayout.JAVA_INT, 0);
        int vb = b.reinterpret(4).get(ValueLayout.JAVA_INT, 0);
        return Integer.compare(va, vb);
    }

    public static void main(String[] args) throws Throwable {
        Linker linker = Linker.nativeLinker();
        System.out.println("linker_class=" + linker.getClass().getSimpleName());
        SymbolLookup stdlib = linker.defaultLookup();

        MethodHandle abs = linker.downcallHandle(
            stdlib.find("abs").orElseThrow(),
            FunctionDescriptor.of(ValueLayout.JAVA_INT, ValueLayout.JAVA_INT)
        );
        MethodHandle pow = linker.downcallHandle(
            stdlib.find("pow").orElseThrow(),
            FunctionDescriptor.of(
                ValueLayout.JAVA_DOUBLE,
                ValueLayout.JAVA_DOUBLE,
                ValueLayout.JAVA_DOUBLE
            )
        );
        System.out.println("fb_abs=" + (int) abs.invokeExact(-42));
        System.out.println("fb_pow=" + (long) Math.round((double) pow.invokeExact(3.0, 4.0)));

        MethodHandle snprintf = linker.downcallHandle(
            stdlib.find("snprintf").orElseThrow(),
            FunctionDescriptor.of(
                ValueLayout.JAVA_INT,
                ValueLayout.ADDRESS,
                ValueLayout.JAVA_LONG,
                ValueLayout.ADDRESS,
                ValueLayout.JAVA_INT,
                ValueLayout.JAVA_DOUBLE,
                ValueLayout.ADDRESS
            ),
            Linker.Option.firstVariadicArg(3)
        );
        try (Arena arena = Arena.ofConfined()) {
            MemorySegment buf = arena.allocate(128);
            MemorySegment fmt = arena.allocateFrom("v=%d,%.1f,%s");
            MemorySegment tag = arena.allocateFrom("fb");
            int n = (int) snprintf.invokeExact(buf, 128L, fmt, 7, 2.5, tag);
            System.out.println("fb_snprintf=" + n + ":" + buf.getString(0));
        }

        StructLayout lldivLayout = MemoryLayout.structLayout(
            ValueLayout.JAVA_LONG.withName("quot"),
            ValueLayout.JAVA_LONG.withName("rem")
        );
        MethodHandle lldivFn = linker.downcallHandle(
            stdlib.find("lldiv").orElseThrow(),
            FunctionDescriptor.of(lldivLayout, ValueLayout.JAVA_LONG, ValueLayout.JAVA_LONG)
        );
        try (Arena arena = Arena.ofConfined()) {
            MemorySegment res = (MemorySegment) lldivFn.invokeExact((SegmentAllocator) arena, 123456789L, 100L);
            System.out.println("fb_lldiv=" + res.get(ValueLayout.JAVA_LONG, 0) + "," + res.get(ValueLayout.JAVA_LONG, 8));
        }

        StructLayout capturedLayout = Linker.Option.captureStateLayout();
        VarHandle errnoHandle = capturedLayout.varHandle(MemoryLayout.PathElement.groupElement("errno"));
        MethodHandle strtoll = linker.downcallHandle(
            stdlib.find("strtoll").orElseThrow(),
            FunctionDescriptor.of(
                ValueLayout.JAVA_LONG,
                ValueLayout.ADDRESS,
                ValueLayout.ADDRESS,
                ValueLayout.JAVA_INT
            ),
            Linker.Option.captureCallState("errno")
        );
        try (Arena arena = Arena.ofConfined()) {
            MemorySegment state = arena.allocate(capturedLayout);
            MemorySegment bad = arena.allocateFrom("99999999999999999999999999999999999");
            long res = (long) strtoll.invokeExact(state, bad, MemorySegment.NULL, 10);
            int errnoVal = (int) errnoHandle.get(state, 0L);
            System.out.println("fb_errno=" + (res == Long.MAX_VALUE) + "," + (errnoVal != 0));
        }

        MethodHandle criticalStrlen = linker.downcallHandle(
            stdlib.find("strlen").orElseThrow(),
            FunctionDescriptor.of(ValueLayout.JAVA_LONG, ValueLayout.ADDRESS),
            Linker.Option.critical(true)
        );
        byte[] heapBytes = "fallback-heap\0".getBytes(StandardCharsets.UTF_8);
        System.out.println("fb_heap_strlen=" + (long) criticalStrlen.invokeExact(MemorySegment.ofArray(heapBytes)));

        MethodHandle qsort = linker.downcallHandle(
            stdlib.find("qsort").orElseThrow(),
            FunctionDescriptor.ofVoid(
                ValueLayout.ADDRESS,
                ValueLayout.JAVA_LONG,
                ValueLayout.JAVA_LONG,
                ValueLayout.ADDRESS
            )
        );
        MethodHandle cmpMH = MethodHandles.lookup().findStatic(
            Test.class,
            "compareInts",
            MethodType.methodType(int.class, MemorySegment.class, MemorySegment.class)
        );
        FunctionDescriptor cmpDesc = FunctionDescriptor.of(
            ValueLayout.JAVA_INT,
            ValueLayout.ADDRESS,
            ValueLayout.ADDRESS
        );
        try (Arena arena = Arena.ofConfined()) {
            MemorySegment closure = linker.upcallStub(cmpMH, cmpDesc, arena);
            MemorySegment arr = arena.allocateFrom(ValueLayout.JAVA_INT, new int[] { 9, -2, 5, 1, 0 });
            qsort.invokeExact(arr, 5L, 4L, closure);
            StringBuilder sb = new StringBuilder();
            for (int i = 0; i < 5; i++) {
                if (i > 0) sb.append(',');
                sb.append(arr.getAtIndex(ValueLayout.JAVA_INT, i));
            }
            System.out.println("fb_qsort=" + sb);
        }
    }
}
"#;

#[test]
fn fallback_linker_end_to_end() -> Result<()> {
    let class_dir = compile_java_source(
        JAVA_25_VERSION,
        "fallback_linker",
        FALLBACK_LINKER_SOURCE,
        &[],
    )?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    runtime.block_on(async {
        let stdout = SharedBuffer::default();
        let config = ConfigurationBuilder::new()
            .java_version(JAVA_25_VERSION)
            .class_path(ClassPath::from(std::slice::from_ref(&class_dir)))
            .main_class("Test")
            .add_runtime_argument("--enable-native-access=ALL-UNNAMED")
            .add_system_property("jdk.internal.foreign.CABI", "FALLBACK")
            .stdout(Arc::new(tokio::sync::Mutex::new(stdout.clone())))
            .build()?;
        let vm = VM::new(config).await?;
        vm.invoke_main(&[] as &[&str]).await?;

        let expected = concat!(
            "linker_class=FallbackLinker\n",
            "fb_abs=42\n",
            "fb_pow=81\n",
            "fb_snprintf=10:v=7,2.5,fb\n",
            "fb_lldiv=1234567,89\n",
            "fb_errno=true,true\n",
            "fb_heap_strlen=13\n",
            "fb_qsort=-2,0,1,5,9\n",
        );
        assert_eq!(stdout.into_string(), expected);
        Ok(())
    })
}

#[test]
fn fallback_linker_matches_the_host_for_callback_and_buffer_layouts() -> Result<()> {
    let home = common::java::home(JAVA_25_VERSION)?;
    let runtime = tokio::runtime::Runtime::new()?;
    for (name, source) in [
        (
            "fallback_scalar_callbacks",
            include_str!("../../tests/conformance/api/foreign/ffm/linker_upcalls/Test.java"),
        ),
        (
            "fallback_nested_callbacks",
            include_str!(
                "../../tests/conformance/api/foreign/ffm/linker_nested_upcalls_and_critical_arrays/Test.java"
            ),
        ),
        (
            "fallback_structs",
            include_str!(
                "../../tests/conformance/api/foreign/ffm/linker_structs_and_capture_state/Test.java"
            ),
        ),
    ] {
        let classes = compile_java_source(JAVA_25_VERSION, name, source, &[])?;
        let mut java = common::java::command(&home, "java");
        java.arg("--enable-native-access=ALL-UNNAMED")
            .arg("-cp")
            .arg(&classes)
            .arg("Test");
        let expected = common::process::run(&mut java, Duration::from_secs(45))?;
        assert_eq!(expected.exit_code, Some(0), "{name}: {}", expected.stderr);
        let output = SharedBuffer::default();
        let config = ConfigurationBuilder::new()
            .java_version(JAVA_25_VERSION)
            .class_path(ClassPath::from(std::slice::from_ref(&classes)))
            .main_class("Test")
            .add_runtime_argument("--enable-native-access=ALL-UNNAMED")
            .add_system_property("jdk.internal.foreign.CABI", "FALLBACK")
            .stdout(Arc::new(tokio::sync::Mutex::new(output.clone())))
            .build()?;
        runtime.block_on(async { VM::new(config).await?.invoke_main(&[] as &[&str]).await })?;
        assert_eq!(
            output.into_string(),
            expected.stdout.replace("\r\n", "\n"),
            "{name}"
        );
    }
    Ok(())
}

const ABI_STRUCTS_AND_FOREIGN_THREAD_SOURCE: &str = r#"
import java.lang.foreign.*;
import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;

public class Test {
    private static final StructLayout VEC4D = MemoryLayout.structLayout(
        ValueLayout.JAVA_DOUBLE.withName("a"),
        ValueLayout.JAVA_DOUBLE.withName("b"),
        ValueLayout.JAVA_DOUBLE.withName("c"),
        ValueLayout.JAVA_DOUBLE.withName("d")
    );

    private static final StructLayout BIG4 = MemoryLayout.structLayout(
        ValueLayout.JAVA_LONG.withName("a"),
        ValueLayout.JAVA_LONG.withName("b"),
        ValueLayout.JAVA_LONG.withName("c"),
        ValueLayout.JAVA_LONG.withName("d")
    );

    private static final StructLayout MIXED = MemoryLayout.structLayout(ValueLayout.JAVA_DOUBLE, ValueLayout.JAVA_LONG);

    private static MemorySegment adjustMixed(MemorySegment input) {
        MemorySegment output = Arena.ofAuto().allocate(MIXED);
        output.set(ValueLayout.JAVA_DOUBLE, 0, 2.0 * input.get(ValueLayout.JAVA_DOUBLE, 0));
        output.set(ValueLayout.JAVA_LONG, 8, input.get(ValueLayout.JAVA_LONG, 8) + 1);
        return output;
    }

    private static MemorySegment scaleVec4d(MemorySegment input, double factor) {
        MemorySegment out = Arena.ofAuto().allocate(VEC4D);
        out.set(ValueLayout.JAVA_DOUBLE, 0, input.get(ValueLayout.JAVA_DOUBLE, 0) * factor);
        out.set(ValueLayout.JAVA_DOUBLE, 8, input.get(ValueLayout.JAVA_DOUBLE, 8) * factor);
        out.set(ValueLayout.JAVA_DOUBLE, 16, input.get(ValueLayout.JAVA_DOUBLE, 16) * factor);
        out.set(ValueLayout.JAVA_DOUBLE, 24, input.get(ValueLayout.JAVA_DOUBLE, 24) * factor);
        return out;
    }

    private static double weightedVectors(MemorySegment a, MemorySegment b, MemorySegment c, float f, double d) {
        double sum = f * 13 + d * 14;
        int weight = 1;
        for (MemorySegment vector : new MemorySegment[]{a, b, c}) {
            for (int i = 0; i < 4; i++) sum += weight++ * vector.getAtIndex(ValueLayout.JAVA_DOUBLE, i);
        }
        return sum;
    }

    private static double checkSpilledVectors(Linker linker, Arena arena, long caller) throws Throwable {
        FunctionDescriptor signature = FunctionDescriptor.of(ValueLayout.JAVA_DOUBLE,
                VEC4D, VEC4D, VEC4D, ValueLayout.JAVA_FLOAT, ValueLayout.JAVA_DOUBLE);
        MethodHandle target = MethodHandles.lookup().findStatic(Test.class, "weightedVectors", signature.toMethodType());
        MemorySegment callback = linker.upcallStub(target, signature, arena);
        MethodHandle call = linker.downcallHandle(MemorySegment.ofAddress(caller),
                FunctionDescriptor.of(ValueLayout.JAVA_DOUBLE, ValueLayout.ADDRESS));
        return (double)call.invokeExact(callback);
    }

    private static long foreignThreadAdd(long a, long b) {
        if (Thread.currentThread() == null) {
            throw new AssertionError("Thread.currentThread() was null on foreign OS thread");
        }
        return a * 100L + b;
    }

    public static String runChecks(long vec4dFn, long big4Fn, long vec4dUpcallCaller, long foreignThreadCaller, long mixedCaller, long vectorCaller) throws Throwable {
        Linker linker = Linker.nativeLinker();
        try (Arena arena = Arena.ofConfined()) {
            // 1. 4-double HFA struct pass & return
            MethodHandle vec4dAdd = linker.downcallHandle(
                MemorySegment.ofAddress(vec4dFn),
                FunctionDescriptor.of(VEC4D, VEC4D, VEC4D)
            );
            MemorySegment v1 = arena.allocate(VEC4D);
            v1.set(ValueLayout.JAVA_DOUBLE, 0, 1.0);
            v1.set(ValueLayout.JAVA_DOUBLE, 8, 2.0);
            v1.set(ValueLayout.JAVA_DOUBLE, 16, 3.0);
            v1.set(ValueLayout.JAVA_DOUBLE, 24, 4.0);
            MemorySegment v2 = arena.allocate(VEC4D);
            v2.set(ValueLayout.JAVA_DOUBLE, 0, 10.5);
            v2.set(ValueLayout.JAVA_DOUBLE, 8, 20.5);
            v2.set(ValueLayout.JAVA_DOUBLE, 16, 30.5);
            v2.set(ValueLayout.JAVA_DOUBLE, 24, 40.5);
            MemorySegment vsum = (MemorySegment) vec4dAdd.invokeExact((SegmentAllocator) arena, v1, v2);
            String hfaOut = vsum.get(ValueLayout.JAVA_DOUBLE, 0) + ","
                + vsum.get(ValueLayout.JAVA_DOUBLE, 8) + ","
                + vsum.get(ValueLayout.JAVA_DOUBLE, 16) + ","
                + vsum.get(ValueLayout.JAVA_DOUBLE, 24);

            // 2. >16B non-HFA struct indirect pass & return
            MethodHandle big4Transform = linker.downcallHandle(
                MemorySegment.ofAddress(big4Fn),
                FunctionDescriptor.of(BIG4, BIG4, ValueLayout.JAVA_LONG)
            );
            MemorySegment b1 = arena.allocate(BIG4);
            b1.set(ValueLayout.JAVA_LONG, 0, 10L);
            b1.set(ValueLayout.JAVA_LONG, 8, 20L);
            b1.set(ValueLayout.JAVA_LONG, 16, 30L);
            b1.set(ValueLayout.JAVA_LONG, 24, 40L);
            MemorySegment bres = (MemorySegment) big4Transform.invokeExact((SegmentAllocator) arena, b1, 3L);
            String bigOut = bres.get(ValueLayout.JAVA_LONG, 0) + ","
                + bres.get(ValueLayout.JAVA_LONG, 8) + ","
                + bres.get(ValueLayout.JAVA_LONG, 16) + ","
                + bres.get(ValueLayout.JAVA_LONG, 24);

            // 3. Multi-register HFA return from Java upcall stub (needsReturnBuffer == true!)
            MethodHandle scaleMH = MethodHandles.lookup().findStatic(
                Test.class,
                "scaleVec4d",
                MethodType.methodType(MemorySegment.class, MemorySegment.class, double.class)
            );
            MemorySegment scaleStub = linker.upcallStub(
                scaleMH,
                FunctionDescriptor.of(VEC4D, VEC4D, ValueLayout.JAVA_DOUBLE),
                arena
            );
            MethodHandle callVec4dUpcall = linker.downcallHandle(
                MemorySegment.ofAddress(vec4dUpcallCaller),
                FunctionDescriptor.of(VEC4D, ValueLayout.ADDRESS, VEC4D, ValueLayout.JAVA_DOUBLE)
            );
            MemorySegment vscaled = (MemorySegment) callVec4dUpcall.invokeExact(
                (SegmentAllocator) arena,
                scaleStub,
                v1,
                2.5
            );
            String upcallHfaOut = vscaled.get(ValueLayout.JAVA_DOUBLE, 0) + ","
                + vscaled.get(ValueLayout.JAVA_DOUBLE, 8) + ","
                + vscaled.get(ValueLayout.JAVA_DOUBLE, 16) + ","
                + vscaled.get(ValueLayout.JAVA_DOUBLE, 24);

            // 4. Foreign OS thread invoking a Java upcall stub
            MethodHandle foreignMH = MethodHandles.lookup().findStatic(
                Test.class,
                "foreignThreadAdd",
                MethodType.methodType(long.class, long.class, long.class)
            );
            MemorySegment foreignStub = linker.upcallStub(
                foreignMH,
                FunctionDescriptor.of(ValueLayout.JAVA_LONG, ValueLayout.JAVA_LONG, ValueLayout.JAVA_LONG),
                arena
            );
            MethodHandle invokeForeign = linker.downcallHandle(
                MemorySegment.ofAddress(foreignThreadCaller),
                FunctionDescriptor.of(
                    ValueLayout.JAVA_LONG,
                    ValueLayout.ADDRESS,
                    ValueLayout.JAVA_LONG,
                    ValueLayout.JAVA_LONG
                )
            );
            long foreignRes = (long) invokeForeign.invokeExact(foreignStub, 7L, 89L);

            MethodHandle adjust = MethodHandles.lookup().findStatic(Test.class, "adjustMixed",
                    MethodType.methodType(MemorySegment.class, MemorySegment.class));
            MemorySegment stub = linker.upcallStub(adjust, FunctionDescriptor.of(MIXED, MIXED), arena);
            MethodHandle mixed = linker.downcallHandle(MemorySegment.ofAddress(mixedCaller),
                    FunctionDescriptor.of(MIXED, ValueLayout.ADDRESS, MIXED));
            MemorySegment input = arena.allocate(MIXED);
            input.set(ValueLayout.JAVA_DOUBLE, 0, 7.25);
            input.set(ValueLayout.JAVA_LONG, 8, 5000000000L);
            MemorySegment output = (MemorySegment) mixed.invokeExact((SegmentAllocator)arena, stub, input);
            String mixedOut = output.get(ValueLayout.JAVA_DOUBLE, 0) + "," + output.get(ValueLayout.JAVA_LONG, 8);

            return hfaOut + "|" + bigOut + "|" + upcallHfaOut + "|" + foreignRes + "|" + mixedOut + "|" + checkSpilledVectors(linker, arena, vectorCaller);
        }
    }
}
"#;

#[test]
fn hfa_large_structs_and_foreign_os_thread_upcalls_native_and_fallback() -> Result<()> {
    let class_dir = compile_java_source(
        JAVA_25_VERSION,
        "abi_structs_and_foreign_thread",
        ABI_STRUCTS_AND_FOREIGN_THREAD_SOURCE,
        &[],
    )?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    let vec4d_fn = (native_vec4d_add as *const ())
        .expose_provenance()
        .cast_signed() as i64;
    let big4_fn = (native_big4_transform as *const ())
        .expose_provenance()
        .cast_signed() as i64;
    let vec4d_upcall_caller = (native_call_vec4d_upcall as *const ())
        .expose_provenance()
        .cast_signed() as i64;
    let mixed_caller = (native_call_mixed_upcall as *const ())
        .expose_provenance()
        .cast_signed() as i64;
    let vector_caller = (native_call_spilled_vectors as *const ())
        .expose_provenance()
        .cast_signed() as i64;
    let foreign_thread_caller = (native_call_on_foreign_thread as *const ())
        .expose_provenance()
        .cast_signed() as i64;

    runtime.block_on(async {
        for cabi in [None, Some("FALLBACK")] {
            let mut builder = ConfigurationBuilder::new()
                .java_version(JAVA_25_VERSION)
                .class_path(ClassPath::from(std::slice::from_ref(&class_dir)))
                .allow_native_memory_access(true);
            if let Some(mode) = cabi {
                builder = builder.add_system_property("jdk.internal.foreign.CABI", mode);
            }
            let vm = VM::new(builder.build()?).await?;
            let result = vm
                .try_invoke(
                    "Test",
                    "runChecks(JJJJJJ)Ljava/lang/String;",
                    &[
                        Value::Long(vec4d_fn),
                        Value::Long(big4_fn),
                        Value::Long(vec4d_upcall_caller),
                        Value::Long(foreign_thread_caller),
                        Value::Long(mixed_caller),
                        Value::Long(vector_caller),
                    ],
                )
                .await?
                .as_string()?;
            assert_eq!(
                result,
                "11.5,22.5,33.5,44.5|30,61,92,123|2.5,5.0,7.5,10.0|789|15.0,4999999994|706.0",
                "mismatch for CABI={cabi:?}"
            );
        }
        Ok(())
    })
}

const JDK17_CLINKER_SOURCE: &str = r#"
import jdk.incubator.foreign.*;
import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;

public class Test {
    private static int cmp(MemoryAddress a, MemoryAddress b) {
        int va = MemoryAccess.getIntAtOffset(MemorySegment.globalNativeSegment(), a.toRawLongValue());
        int vb = MemoryAccess.getIntAtOffset(MemorySegment.globalNativeSegment(), b.toRawLongValue());
        return Integer.compare(va, vb);
    }

    public static void main(String[] args) throws Throwable {
        CLinker linker = CLinker.getInstance();
        SymbolLookup stdlib = CLinker.systemLookup();

        MethodHandle strlen = linker.downcallHandle(
            stdlib.lookup("strlen").orElseThrow(),
            MethodType.methodType(long.class, MemoryAddress.class),
            FunctionDescriptor.of(CLinker.C_LONG_LONG, CLinker.C_POINTER)
        );
        MethodHandle abs = linker.downcallHandle(
            stdlib.lookup("abs").orElseThrow(),
            MethodType.methodType(int.class, int.class),
            FunctionDescriptor.of(CLinker.C_INT, CLinker.C_INT)
        );
        MethodHandle sin = linker.downcallHandle(
            stdlib.lookup("sin").orElseThrow(),
            MethodType.methodType(double.class, double.class),
            FunctionDescriptor.of(CLinker.C_DOUBLE, CLinker.C_DOUBLE)
        );
        MethodHandle qsort = linker.downcallHandle(
            stdlib.lookup("qsort").orElseThrow(),
            MethodType.methodType(void.class, MemoryAddress.class, long.class, long.class, MemoryAddress.class),
            FunctionDescriptor.ofVoid(CLinker.C_POINTER, CLinker.C_LONG_LONG, CLinker.C_LONG_LONG, CLinker.C_POINTER)
        );

        try (ResourceScope scope = ResourceScope.newConfinedScope()) {
            MemorySegment str = CLinker.toCString("jdk17-clinker", scope);
            System.out.println("jdk17_strlen=" + (long) strlen.invokeExact(str.address()));
            System.out.println("jdk17_abs=" + (int) abs.invokeExact(-77));
            System.out.println("jdk17_sin0=" + ((double) sin.invokeExact(0.0) == 0.0));

            MethodHandle cmpMH = MethodHandles.lookup().findStatic(
                Test.class,
                "cmp",
                MethodType.methodType(int.class, MemoryAddress.class, MemoryAddress.class)
            );
            MemoryAddress stub = linker.upcallStub(
                cmpMH,
                FunctionDescriptor.of(CLinker.C_INT, CLinker.C_POINTER, CLinker.C_POINTER),
                scope
            );
            MemorySegment arr = MemorySegment.allocateNative(4 * 5, 4, scope);
            int[] values = { 8, -3, 12, 0, 4 };
            for (int i = 0; i < values.length; i++) {
                MemoryAccess.setIntAtIndex(arr, i, values[i]);
            }
            qsort.invokeExact(arr.address(), 5L, 4L, stub);
            StringBuilder sb = new StringBuilder();
            for (int i = 0; i < values.length; i++) {
                if (i > 0) sb.append(',');
                sb.append(MemoryAccess.getIntAtIndex(arr, i));
            }
            System.out.println("jdk17_qsort=" + sb);
        }
    }
}
"#;

#[test]
fn jdk17_incubating_clinker_downcall_and_upcall() -> Result<()> {
    let class_dir = compile_java_source(
        JAVA_17_VERSION,
        "jdk17_clinker",
        JDK17_CLINKER_SOURCE,
        &["--add-modules=jdk.incubator.foreign".to_string()],
    )?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    runtime.block_on(async {
        let stdout = SharedBuffer::default();
        let config = ConfigurationBuilder::new()
            .java_version(JAVA_17_VERSION)
            .class_path(ClassPath::from(std::slice::from_ref(&class_dir)))
            .main_class("Test")
            .add_module("jdk.incubator.foreign")
            .add_system_property("jdk.module.enable.native.access.0", "ALL-UNNAMED")
            .stdout(Arc::new(tokio::sync::Mutex::new(stdout.clone())))
            .build()?;
        let vm = VM::new(config).await?;
        vm.invoke_main(&[] as &[&str]).await?;

        let expected = concat!(
            "jdk17_strlen=13\n",
            "jdk17_abs=77\n",
            "jdk17_sin0=true\n",
            "jdk17_qsort=-3,0,4,8,12\n",
        );
        assert_eq!(stdout.into_string(), expected);
        Ok(())
    })
}

const RAW_HOST_GATING_SOURCE: &str = r#"
import java.lang.reflect.Field;
import sun.misc.Unsafe;

public class Test {
    public static void main(String[] args) throws Throwable {
        long hostAddr = Long.parseLong(args[0]);
        Field f = Unsafe.class.getDeclaredField("theUnsafe");
        f.setAccessible(true);
        Unsafe u = (Unsafe) f.get(null);

        try {
            int value = u.getInt(hostAddr);
            System.out.println("host_read=ok:" + Integer.toHexString(value));
        } catch (InternalError e) {
            System.out.println("host_read=blocked");
        }

        try {
            u.putInt(hostAddr, 0x22334455);
            System.out.println("host_write=ok");
        } catch (InternalError e) {
            System.out.println("host_write=blocked");
        }

        long managed = u.allocateMemory(16);
        u.putInt(managed, 0x13579bdf);
        System.out.println("managed_read=" + Integer.toHexString(u.getInt(managed)));
        try {
            u.getInt(managed + 14);
            System.out.println("oob_read=unexpected");
        } catch (InternalError e) {
            System.out.println("oob_read=blocked");
        }
        u.freeMemory(managed);
        try {
            u.getInt(managed);
            System.out.println("freed_read=unexpected");
        } catch (InternalError e) {
            System.out.println("freed_read=blocked");
        }
    }
}
"#;

#[test]
fn raw_host_memory_access_is_gated_by_default_and_never_allows_freed_or_oob_managed_memory()
-> Result<()> {
    let class_dir = compile_java_source(
        JAVA_25_VERSION,
        "raw_host_gating",
        RAW_HOST_GATING_SOURCE,
        &[],
    )?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    let host_buf = Box::new([0x1122_3344i32, 0x5566_7788i32, 0, 0]);
    let host_addr = i64::try_from(std::ptr::from_ref(host_buf.as_ref()).addr())?;
    let host_addr_arg = host_addr.to_string();

    runtime.block_on(async {
        // Default VM blocks raw host access while keeping in-bounds managed memory working.
        let blocked_out = SharedBuffer::default();
        let default_config = ConfigurationBuilder::new()
            .java_version(JAVA_25_VERSION)
            .class_path(ClassPath::from(std::slice::from_ref(&class_dir)))
            .main_class("Test")
            .stdout(Arc::new(tokio::sync::Mutex::new(blocked_out.clone())))
            .build()?;
        let default_vm = VM::new(default_config).await?;
        default_vm.invoke_main(&[host_addr_arg.as_str()]).await?;
        assert_eq!(
            blocked_out.into_string(),
            concat!(
                "host_read=blocked\n",
                "host_write=blocked\n",
                "managed_read=13579bdf\n",
                "oob_read=blocked\n",
                "freed_read=blocked\n",
            )
        );
        assert_eq!(host_buf.first().copied(), Some(0x1122_3344));

        // Opting in via ConfigurationBuilder enables raw host access, while still blocking
        // partially-OOB and freed VM-managed allocations.
        let allowed_out = SharedBuffer::default();
        let allowed_config = ConfigurationBuilder::new()
            .java_version(JAVA_25_VERSION)
            .class_path(ClassPath::from(std::slice::from_ref(&class_dir)))
            .main_class("Test")
            .allow_native_memory_access(true)
            .stdout(Arc::new(tokio::sync::Mutex::new(allowed_out.clone())))
            .build()?;
        let allowed_vm = VM::new(allowed_config).await?;
        allowed_vm.invoke_main(&[host_addr_arg.as_str()]).await?;
        assert_eq!(
            allowed_out.into_string(),
            concat!(
                "host_read=ok:11223344\n",
                "host_write=ok\n",
                "managed_read=13579bdf\n",
                "oob_read=blocked\n",
                "freed_read=blocked\n",
            )
        );
        assert_eq!(host_buf.first().copied(), Some(0x2233_4455));
        drop(host_buf);
        Ok(())
    })
}
