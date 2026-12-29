//! Targeted end-to-end coverage tests for Fast-JIT slow paths (alloc/multianewarray/fields/OSR
//! exceptions/card-mark/static-sync), Register-VM array OOB/switch-yield/poly-MH, virtual-thread
//! monitor preemption, CDS error/fallback modes, and thread sleep/interrupt paths.
#![cfg(not(target_family = "wasm"))]
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions in Result-returning tests"
)]

mod common;

use ristretto_classloader::{JAVA_25_VERSION, Reference, Value};
use ristretto_gc::{Configuration, GarbageCollector};
use ristretto_vm::{ClassPath, ConfigurationBuilder, JavaAgent, Result, ShareMode, VM, VerifyMode};
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

const JAVA_FINAL_SUITE: &str = r#"
import java.lang.invoke.*;

public class FinalCovSuite {
    public static class LazyBox {
        public static int initCount = 0;
        static {
            initCount += 7;
        }
        public int v;
        public LazyBox(int v) { this.v = v; }
    }

    public static class BaseAcc {
        public int superOp(int x) { return x + 13; }
        private int privOp(int x) { return x + 5; }
        public static int callPriv(BaseAcc b, int x) { return b.privOp(x); }
    }

    public static class SubAcc extends BaseAcc {
        @Override
        public int superOp(int x) { return x + 99; }

        public static MethodHandle findSuperOp() throws Throwable {
            return MethodHandles.lookup().findSpecial(
                BaseAcc.class,
                "superOp",
                MethodType.methodType(int.class, int.class),
                SubAcc.class
            );
        }
    }

    public static class CustomErr extends RuntimeException {
        public CustomErr(String m) { super(m); }
    }

    public static class CustomSubErr extends CustomErr {
        public CustomSubErr(String m) { super(m); }
    }

    // ---- Tiny Fast-JIT alloc / multianewarray / array / field helpers ----
    public static int[][] mkMulti2(int a, int b) { return new int[a][b]; }
    public static String[][][] mkMulti3(int a, int b, int c) { return new String[a][b][c]; }
    public static int[] mkIntArr(int n) { return new int[n]; }
    public static double[] mkDblArr(int n) { return new double[n]; }
    public static String[] mkStrArrWarm(int n) { return new String[n]; }
    public static String[] mkStrArrCold(int n) { return new String[n]; }
    public static LazyBox mkLazy(int v) { return new LazyBox(v); }

    public static void storeRef(Object[] a, int i, Object v) { a[i] = v; }
    public static String castStr(Object o) { return (String) o; }
    public static Number castNum(Object o) { return (Number) o; }
    public static Comparable<?> castComp(Object o) { return (Comparable<?>) o; }
    public static String[] castStrArr(Object o) { return (String[]) o; }
    public static int[] castIntArr(Object o) { return (int[]) o; }
    public static boolean isComp(Object o) { return o instanceof Comparable; }
    public static boolean isNum(Object o) { return o instanceof Number; }
    public static boolean isStrArr(Object o) { return o instanceof String[]; }
    public static boolean isIntArr(Object o) { return o instanceof int[]; }
    public static Class<?>[] ldcClasses() {
        return new Class<?>[] { LazyBox.class, String[].class, int[][].class, Comparable.class };
    }
    public static void storeOld(Object[] old, int idx, Object v) { old[idx] = v; }

    public static long osrLoopAndThrow(int n) {
        long s = 0;
        for (int i = 0; i < n; i++) {
            s += (i & 7);
            if (i == n - 1) {
                throw new IllegalStateException("osr-boom-" + s);
            }
        }
        return s;
    }

    public static int throwAndMatchCustom(int kind) {
        try {
            if (kind == 0) throw new CustomSubErr("sub");
            if (kind == 1) throw new CustomErr("base");
            throw new IllegalArgumentException("iae");
        } catch (CustomSubErr e) {
            return 1;
        } catch (CustomErr e) {
            return 2;
        } catch (RuntimeException e) {
            return 3;
        }
    }

    public static int staticSyncCounter = 0;
    public static synchronized int bumpStaticSync(int delta) {
        staticSyncCounter += delta;
        return staticSyncCounter;
    }

    public static int runFastJitAllocFieldsOsrAndSync() throws Throwable {
        int acc = 0;
        // Warm up alloc helpers so Fast-JIT compiles them.
        for (int i = 0; i < 400; i++) {
            acc += mkMulti2(2, 3).length;
            acc += mkMulti3(1, 2, 2).length;
            acc += mkIntArr(3).length;
            acc += mkDblArr(2).length;
            acc += mkStrArrWarm(2).length;
            acc += mkLazy(i).v & 1;
        }
        // Trigger negative array size slow paths inside JITted code.
        try { mkMulti2(-1, 2); } catch (NegativeArraySizeException e) { acc += 10; }
        try { mkMulti2(2, -1); } catch (NegativeArraySizeException e) { acc += 10; }
        try { mkMulti3(1, -1, 2); } catch (NegativeArraySizeException e) { acc += 10; }
        try { mkIntArr(-5); } catch (NegativeArraySizeException e) { acc += 10; }
        try { mkDblArr(-3); } catch (NegativeArraySizeException e) { acc += 10; }
        try { mkStrArrWarm(-2); } catch (NegativeArraySizeException e) { acc += 10; }
        // Cold anewarray negative size on a JITted method whose IC isn't populated yet.
        for (int i = 0; i < 400; i++) {
            try { mkStrArrCold(-1); } catch (NegativeArraySizeException e) { acc += 1; }
        }

        // aastore slow paths: NPE, AIOOBE, ArrayStoreException.
        String[] sa = new String[3];
        for (int i = 0; i < 400; i++) {
            storeRef(sa, i % 3, "ok");
        }
        try { storeRef(null, 0, "x"); } catch (NullPointerException e) { acc += 10; }
        try { storeRef(sa, -1, "x"); } catch (ArrayIndexOutOfBoundsException e) { acc += 10; }
        try { storeRef(sa, 5, "x"); } catch (ArrayIndexOutOfBoundsException e) { acc += 10; }
        try { storeRef(sa, 0, Integer.valueOf(7)); } catch (ArrayStoreException e) { acc += 10; }

        // checkcast & instanceof slow paths (passing + failing across all target shapes).
        Object[] samples = { "hi", Integer.valueOf(3), new String[1], new int[1], new Object(), null };
        for (int i = 0; i < 400; i++) {
            acc += castStr("abc").length();
            acc += castNum(Integer.valueOf(2)).intValue();
            acc += castComp("z").hashCode() & 1;
            acc += castStrArr(sa).length;
            acc += castIntArr(new int[1]).length;
            Object s = samples[i % samples.length];
            if (isComp(s)) acc += 1;
            if (isNum(s)) acc += 1;
            if (isStrArr(s)) acc += 1;
            if (isIntArr(s)) acc += 1;
            acc += ldcClasses().length;
            acc += throwAndMatchCustom(i % 3);
        }
        Object plain = new Object();
        try { castStr(plain); } catch (ClassCastException e) { acc += 10; }
        try { castNum(plain); } catch (ClassCastException e) { acc += 10; }
        try { castComp(plain); } catch (ClassCastException e) { acc += 10; }
        try { castStrArr(plain); } catch (ClassCastException e) { acc += 10; }
        try { castIntArr(plain); } catch (ClassCastException e) { acc += 10; }

        // Old-gen card mark slow path after GC promotes `old`.
        Object[] old = new Object[8];
        System.gc();
        System.gc();
        for (int i = 0; i < 500; i++) {
            storeOld(old, i & 7, new LazyBox(i));
        }
        acc += old[0] != null ? 1 : 0;

        // OSR-compiled loop throwing an uncaught exception directly out of OSR code!
        try {
            osrLoopAndThrow(200_000);
        } catch (IllegalStateException e) {
            if (e.getMessage().startsWith("osr-boom-")) acc += 100;
        }

        // Contended static synchronized across 2 threads in hot JITted code.
        for (int i = 0; i < 300; i++) {
            bumpStaticSync(1);
        }
        Thread t1 = new Thread(() -> {
            for (int i = 0; i < 500; i++) { bumpStaticSync(1); }
        });
        Thread t2 = new Thread(() -> {
            for (int i = 0; i < 500; i++) { bumpStaticSync(1); }
        });
        t1.start();
        t2.start();
        t1.join();
        t2.join();
        acc += staticSyncCounter;

        // Thread.sleep normal + interrupted!
        Thread.sleep(2);
        Thread sleeper = new Thread(() -> {
            try {
                Thread.sleep(5_000);
            } catch (InterruptedException e) {
                bumpStaticSync(10);
            }
        });
        sleeper.start();
        Thread.sleep(10);
        sleeper.interrupt();
        sleeper.join();
        acc += runTier3MegaPhaseShiftAndPicHeal();
        acc += runHotMhFieldVarHandleAndDynamicInvoker();
        return acc;
    }

    // ---- Tier-2/Tier-3 megamorphic phase-shift, PIC healing, and CHA invalidation ----
    public interface Op { int eval(int x); }
    public static final class Op0 implements Op { public int eval(int x) { return x + 1; } }
    public static final class Op1 implements Op { public int eval(int x) { return x + 2; } }
    public static final class Op2 implements Op { public int eval(int x) { return x + 3; } }
    public static final class Op3 implements Op { public int eval(int x) { return x + 4; } }
    public static final class Op4 implements Op { public int eval(int x) { return x + 5; } }
    public static final class Op5 implements Op { public int eval(int x) { return x + 6; } }
    public static final class Op6 implements Op { public int eval(int x) { return x + 7; } }
    public static final class Op7 implements Op { public int eval(int x) { return x + 8; } }
    public static final class Op8 implements Op { public int eval(int x) { return x + 9; } }
    public static final class Op9 implements Op { public int eval(int x) { return x + 10; } }

    public static class ChaBase { public int calc(int x) { return x * 2 + 1; } }
    public static class ChaSub extends ChaBase { @Override public int calc(int x) { return x * 3 + 2; } }

    public static int megaLoop(Op[] ops, int iters) {
        int s = 0;
        int mask = ops.length;
        for (int i = 0; i < iters; i++) {
            s += ops[i % mask].eval(i & 15);
        }
        return s;
    }

    public static int picCall(Op o, int x) { return o.eval(x); }
    public static int chaCall(ChaBase b, int x) { return b.calc(x); }

    public static int runTier3MegaPhaseShiftAndPicHeal() {
        Op[] all10 = {
            new Op0(), new Op1(), new Op2(), new Op3(), new Op4(),
            new Op5(), new Op6(), new Op7(), new Op8(), new Op9()
        };
        Op[] shifted = { new Op7(), new Op8() };
        int sum = 0;
        // Phase 1: 10-way megamorphic dispatch -> Tier 1 -> Tier 2 -> Tier 3
        for (int r = 0; r < 6; r++) {
            sum += megaLoop(all10, 12_000) & 0xFF;
        }
        // Phase 2: phase shift to 2 targets -> triggers Tier 3 -> Reprofile -> Final!
        for (int r = 0; r < 8; r++) {
            sum += megaLoop(shifted, 15_000) & 0xFF;
        }
        // Polymorphic IC healing across 4 receiver types
        for (int k = 0; k < 4; k++) {
            Op op = all10[k];
            for (int i = 0; i < 4_000; i++) {
                sum += picCall(op, i & 7) & 3;
            }
        }
        // CHA monomorphic assumption then invalidate by loading subclass ChaSub
        ChaBase b = new ChaBase();
        for (int i = 0; i < 4_000; i++) {
            sum += chaCall(b, i & 7) & 3;
        }
        ChaBase sub = new ChaSub();
        for (int i = 0; i < 500; i++) {
            sum += chaCall(sub, i & 7) & 3;
        }
        return sum;
    }

    public static class MhFieldsTarget {
        public int iv = 1;
        public long jv = 2L;
        public String sv = "a";
        public static int siv = 3;
        public static String ssv = "b";
    }

    public static int callGetI(MethodHandle h, MhFieldsTarget t) throws Throwable { return (int) h.invokeExact(t); }
    public static void callSetI(MethodHandle h, MhFieldsTarget t, int v) throws Throwable { h.invokeExact(t, v); }
    public static String callGetS(MethodHandle h, MhFieldsTarget t) throws Throwable { return (String) h.invokeExact(t); }
    public static void callSetS(MethodHandle h, MhFieldsTarget t, String v) throws Throwable { h.invokeExact(t, v); }
    public static int callGetSI(MethodHandle h) throws Throwable { return (int) h.invokeExact(); }
    public static void callSetSI(MethodHandle h, int v) throws Throwable { h.invokeExact(v); }
    public static int callDynInv(MethodHandle h, int x) throws Throwable { return (int) h.invokeExact(x); }
    public static int vhGet(VarHandle vh, MhFieldsTarget t) { return (int) vh.get(t); }
    public static void vhSet(VarHandle vh, MhFieldsTarget t, int v) { vh.set(t, v); }
    public static int vhGetExact(VarHandle vh, MhFieldsTarget t) { return (int) vh.get(t); }

    public static int addOne(int x) { return x + 1; }
    public static int addTwo(int x) { return x + 2; }

    public static int runHotMhFieldVarHandleAndDynamicInvoker() throws Throwable {
        MethodHandles.Lookup l = MethodHandles.lookup();
        MethodHandle gI = l.findGetter(MhFieldsTarget.class, "iv", int.class);
        MethodHandle sI = l.findSetter(MhFieldsTarget.class, "iv", int.class);
        MethodHandle gS = l.findGetter(MhFieldsTarget.class, "sv", String.class);
        MethodHandle sS = l.findSetter(MhFieldsTarget.class, "sv", String.class);
        MethodHandle gSI = l.findStaticGetter(MhFieldsTarget.class, "siv", int.class);
        MethodHandle sSI = l.findStaticSetter(MhFieldsTarget.class, "siv", int.class);
        MethodHandle m1 = l.findStatic(FinalCovSuite.class, "addOne", MethodType.methodType(int.class, int.class));
        MethodHandle m2 = l.findStatic(FinalCovSuite.class, "addTwo", MethodType.methodType(int.class, int.class));
        MutableCallSite mcs = new MutableCallSite(m1);
        VolatileCallSite vcs = new VolatileCallSite(m1);
        MethodHandle mcsDyn = mcs.dynamicInvoker();
        MethodHandle vcsDyn = vcs.dynamicInvoker();
        VarHandle vh = l.findVarHandle(MhFieldsTarget.class, "iv", int.class);
        VarHandle vhExact = vh.withInvokeExactBehavior();
        VarHandle vhIndirect = MethodHandles.filterValue(vh, m1, m2);

        MhFieldsTarget t = new MhFieldsTarget();
        int acc = 0;
        for (int i = 0; i < 600; i++) {
            if (i == 300) {
                mcs.setTarget(m2);
                vcs.setTarget(m2);
            }
            callSetI(sI, t, i);
            acc += callGetI(gI, t) & 3;
            callSetS(sS, t, "ok");
            acc += callGetS(gS, t).length();
            callSetSI(sSI, i);
            acc += callGetSI(gSI) & 3;
            acc += callDynInv(mcsDyn, i) & 3;
            acc += callDynInv(vcsDyn, i) & 3;
            vhSet(vh, t, i);
            acc += vhGet(vh, t) & 3;
            acc += vhGetExact(vhExact, t) & 3;
            acc += (int) vhIndirect.get(t) & 3;
        }
        return acc;
    }

    // ---- Tiny Register-VM helpers (no try/catch inside -> always lowered to RegProgram) ----
    public static byte ldB(byte[] a, int i) { return a[i]; }
    public static boolean ldZ(boolean[] a, int i) { return a[i]; }
    public static char ldC(char[] a, int i) { return a[i]; }
    public static short ldS(short[] a, int i) { return a[i]; }
    public static int ldI(int[] a, int i) { return a[i]; }
    public static long ldJ(long[] a, int i) { return a[i]; }
    public static float ldF(float[] a, int i) { return a[i]; }
    public static double ldD(double[] a, int i) { return a[i]; }
    public static Object ldA(Object[] a, int i) { return a[i]; }

    public static void stB(byte[] a, int i, byte v) { a[i] = v; }
    public static void stZ(boolean[] a, int i, boolean v) { a[i] = v; }
    public static void stC(char[] a, int i, char v) { a[i] = v; }
    public static void stS(short[] a, int i, short v) { a[i] = v; }
    public static void stI(int[] a, int i, int v) { a[i] = v; }
    public static void stJ(long[] a, int i, long v) { a[i] = v; }
    public static void stF(float[] a, int i, float v) { a[i] = v; }
    public static void stD(double[] a, int i, double v) { a[i] = v; }
    public static void stA(Object[] a, int i, Object v) { a[i] = v; }

    public static int invokeMhSpecial(MethodHandle mh, SubAcc sub, int x) throws Throwable {
        return (int) mh.invokeExact(sub, x);
    }

    public static int ldcAllSync(int sel) {
        int a = 100_001;
        long b = 1_000_000_003L;
        float c = 3.25f;
        double d = 9.75;
        String s = "reg-ldc";
        Class<?> k = LazyBox.class;
        return sel + (a & 0xFF) + (int) (b & 0xFF) + (int) c + (int) d + s.length() + k.getName().length();
    }

    public static int regTableSwitchLoop(int n) {
        int acc = 0;
        int state = 0;
        for (int i = 0; i < n; i++) {
            switch (state) {
                case 0: acc += 1; state = 1; break;
                case 1: acc += 2; state = 2; break;
                case 2: acc += 3; state = 3; break;
                case 3: acc += 4; state = 0; break;
                default: acc += 5; state = 0; break;
            }
        }
        return acc;
    }

    public static int regLookupSwitchLoop(int n) {
        int acc = 0;
        int state = 10;
        for (int i = 0; i < n; i++) {
            switch (state) {
                case 10: acc += 1; state = 1000; break;
                case 1000: acc += 2; state = 100000; break;
                case 100000: acc += 3; state = 10; break;
                default: acc += 4; state = 10; break;
            }
        }
        return acc;
    }

    public static int runRegVmTinyHelpers() throws Throwable {
        byte[] ba = new byte[2];
        boolean[] za = new boolean[2];
        char[] ca = new char[2];
        short[] sa = new short[2];
        int[] ia = new int[2];
        long[] ja = new long[2];
        float[] fa = new float[2];
        double[] da = new double[2];
        String[] oa = new String[2];
        BaseAcc base = new BaseAcc();
        SubAcc sub = new SubAcc();
        MethodHandle superMh = SubAcc.findSuperOp();
        int acc = 0;

        // Warm up every tiny helper so Reg-VM lowers and executes them!
        for (int i = 0; i < 60; i++) {
            stB(ba, 0, (byte) 1); acc += ldB(ba, 0);
            stZ(za, 0, true); acc += ldZ(za, 0) ? 1 : 0;
            stC(ca, 0, 'A'); acc += ldC(ca, 0);
            stS(sa, 0, (short) 2); acc += ldS(sa, 0);
            stI(ia, 0, 3); acc += ldI(ia, 0);
            stJ(ja, 0, 4L); acc += (int) ldJ(ja, 0);
            stF(fa, 0, 1.0f); acc += (int) ldF(fa, 0);
            stD(da, 0, 2.0); acc += (int) ldD(da, 0);
            stA(oa, 0, "x"); acc += ldA(oa, 0) != null ? 1 : 0;
            acc += mkStrArrWarm(1).length;
            acc += BaseAcc.callPriv(base, i);
            acc += invokeMhSpecial(superMh, sub, i);
            acc += ldcAllSync(i);
        }

        // Trigger OOB on ALL 9 array types (load + store) inside Reg-VM!
        int[] badIdx = { -1, 5 };
        for (int idx : badIdx) {
            try { ldB(ba, idx); } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
            try { ldZ(za, idx); } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
            try { ldC(ca, idx); } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
            try { ldS(sa, idx); } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
            try { ldI(ia, idx); } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
            try { ldJ(ja, idx); } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
            try { ldF(fa, idx); } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
            try { ldD(da, idx); } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
            try { ldA(oa, idx); } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }

            try { stB(ba, idx, (byte) 1); } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
            try { stZ(za, idx, true); } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
            try { stC(ca, idx, 'a'); } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
            try { stS(sa, idx, (short) 1); } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
            try { stI(ia, idx, 1); } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
            try { stJ(ja, idx, 1L); } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
            try { stF(fa, idx, 1.0f); } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
            try { stD(da, idx, 1.0); } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
            try { stA(oa, idx, "x"); } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
        }
        // Negative anewarray + null receiver invokespecial in Reg-VM.
        try { mkStrArrWarm(-1); } catch (NegativeArraySizeException e) { acc += 1; }
        try { BaseAcc.callPriv(null, 1); } catch (NullPointerException e) { acc += 1; }
        try { stA(oa, 0, Integer.valueOf(9)); } catch (ArrayStoreException e) { acc += 1; }

        // Long switch loops in Reg-VM to hit tick yield!
        acc += regTableSwitchLoop(20_000);
        acc += regLookupSwitchLoop(20_000);
        return acc;
    }

    public static int runVirtualThreadMonitorContention() throws Throwable {
        final Object lock = new Object();
        final int[] count = new int[] { 0 };
        Thread[] vts = new Thread[4];
        synchronized (lock) {
            for (int i = 0; i < vts.length; i++) {
                vts[i] = Thread.ofVirtual().start(() -> {
                    synchronized (lock) {
                        count[0] += 1;
                    }
                });
            }
            Thread.sleep(25);
        }
        for (Thread vt : vts) {
            vt.join();
        }
        return count[0];
    }
}
"#;

fn compile_final_fixture() -> Result<PathBuf> {
    static DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
    let mut guard = DIR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(dir) = guard.as_ref() {
        return Ok(dir.clone());
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let base = root.join(format!("../target/vm-final-cov-{}", std::process::id()));
    let src_dir = base.join("src");
    let cls_dir = base.join("classes");
    fs::create_dir_all(&src_dir)?;
    fs::create_dir_all(&cls_dir)?;
    let java_file = src_dir.join("FinalCovSuite.java");
    fs::write(&java_file, JAVA_FINAL_SUITE)?;
    let home = common::java::home(JAVA_25_VERSION)?;
    let output = common::java::compile_sources(
        &home,
        &src_dir,
        &cls_dir,
        &[java_file],
        &[],
        None,
        false,
        Duration::from_secs(60),
    )?;
    assert!(
        output.success(),
        "javac failed:\nstdout: {}\nstderr: {}",
        output.stdout,
        output.stderr
    );
    *guard = Some(cls_dir.clone());
    Ok(cls_dir)
}

#[test]
fn fast_jit_alloc_fields_osr_throw_and_static_sync_coverage() -> Result<()> {
    let classes = compile_final_fixture()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let gc = GarbageCollector::with_config(
            Configuration::builder()
                .max_heap_bytes(64 * 1024 * 1024)
                .threads(2)
                .build(),
        );
        let config = ConfigurationBuilder::new()
            .garbage_collector(gc)
            .java_version(JAVA_25_VERSION)
            .class_path(ClassPath::from(std::slice::from_ref(&classes)))
            .interpreted(false)
            .batch_compilation(true)
            .build()?;
        let vm = VM::new(config).await?;
        assert!(vm.is_jit_enabled());

        let total = vm
            .try_invoke(
                "FinalCovSuite",
                "runFastJitAllocFieldsOsrAndSync()I",
                &[] as &[Value],
            )
            .await?
            .as_i32()?;
        assert!(total > 1000, "unexpected total: {total}");

        let vt_done = vm
            .try_invoke(
                "FinalCovSuite",
                "runVirtualThreadMonitorContention()I",
                &[] as &[Value],
            )
            .await?
            .as_i32()?;
        assert_eq!(vt_done, 4);
        Ok(())
    })
}

#[test]
fn reg_vm_array_oob_switch_yield_poly_mh_and_cds_error_modes() -> Result<()> {
    let classes = compile_final_fixture()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        // 1. Interpreted Reg-VM tiny helpers covering all 18 array OOB arms, negative anewarray,
        //    null-receiver invokespecial, findSpecial poly MH, ldc sync, switch loops, and VT contention.
        {
            let gc = GarbageCollector::with_config(
                Configuration::builder()
                    .max_heap_bytes(64 * 1024 * 1024)
                    .threads(2)
                    .build(),
            );
            let config = ConfigurationBuilder::new()
                .garbage_collector(gc)
                .java_version(JAVA_25_VERSION)
                .class_path(ClassPath::from(std::slice::from_ref(&classes)))
                .verify_mode(VerifyMode::None)
                .interpreted(true)
                .build()?;
            let vm = VM::new(config).await?;
            let total = vm
                .try_invoke("FinalCovSuite", "runRegVmTinyHelpers()I", &[] as &[Value])
                .await?
                .as_i32()?;
            assert!(total > 0);
            let vt_done = vm
                .try_invoke(
                    "FinalCovSuite",
                    "runVirtualThreadMonitorContention()I",
                    &[] as &[Value],
                )
                .await?
                .as_i32()?;
            assert_eq!(vt_done, 4);
        }

        // 2. CDS ShareMode::On with corrupt archive fails cleanly; ShareMode::Auto falls back cleanly.
        let dir = tempfile::tempdir()?;
        let corrupt = dir.path().join("corrupt.rcds");
        fs::write(&corrupt, b"NOT_A_VALID_CDS_ARCHIVE")?;
        let missing = dir.path().join("missing.rcds");

        let cfg_missing_on = ConfigurationBuilder::new()
            .java_version(JAVA_25_VERSION)
            .class_data_archive(missing)
            .share_mode(ShareMode::On)
            .interpreted(true)
            .build()?;
        assert!(VM::new(cfg_missing_on).await.is_err());

        let cfg_corrupt_on = ConfigurationBuilder::new()
            .java_version(JAVA_25_VERSION)
            .class_data_archive(corrupt.clone())
            .share_mode(ShareMode::On)
            .interpreted(true)
            .build()?;
        assert!(VM::new(cfg_corrupt_on).await.is_err());

        let cfg_corrupt_auto = ConfigurationBuilder::new()
            .java_version(JAVA_25_VERSION)
            .class_data_archive(corrupt)
            .share_mode(ShareMode::Auto)
            .interpreted(true)
            .build()?;
        let vm_auto = VM::new(cfg_corrupt_auto).await?;
        assert!(!vm_auto.is_cds_archive_active());
        Ok(())
    })
}

const JAVA_WAVE5_SUITE: &str = r#"
import java.lang.invoke.*;

public class Wave5Suite {
    public static class FailingInit {
        static {
            if (true) throw new RuntimeException("clinit boom");
        }
        public int x = 1;
    }

    public static class LazyMhTarget {
        public static int S_INT = 10;
        public static long S_LONG = 20L;
        public static float S_FLOAT = 1.5f;
        public static double S_DOUBLE = 2.5;
        public static String S_STR = "lazy";
        static {
            S_INT += 5;
        }
        public int iField = 3;
        public long jField = 4L;
        public float fField = 3.5f;
        public double dField = 4.5;
        public String sField = "inst";
        public volatile int vField = 7;
        public volatile long vjField = 9L;
        public volatile String vsField = "vol";
    }

    public static class PolyBase {
        public int op(int x) { return x + 1; }
    }
    public static class PolyA extends PolyBase {
        @Override public int op(int x) { return x + 10; }
    }
    public static class PolyB extends PolyBase {
        @Override public int op(int x) { return x + 20; }
    }
    public static class PolyC extends PolyBase {
        @Override public int op(int x) { return x + 30; }
    }

    public interface IfaceOp {
        int apply(int x);
    }
    public static class IfaceImpl implements IfaceOp {
        @Override public int apply(int x) { return x * 3; }
    }

    public static class SpecialBase {
        public int spec(int x) { return x + 41; }
    }
    public static class SpecialSub extends SpecialBase {
        @Override public int spec(int x) { return x + 999; }
        public static MethodHandle findSpec() throws Throwable {
            return MethodHandles.lookup().findSpecial(
                SpecialBase.class,
                "spec",
                MethodType.methodType(int.class, int.class),
                SpecialSub.class
            );
        }
    }

    // ---- 1. Fast-throw stackless singletons (> 1024 throws each in JIT) ----
    private static int triggerNpe(String s) { return s.length(); }
    private static int triggerAioobe(int[] a, int i) { return a[i]; }
    private static int triggerArith(int a, int b) { return a / b; }

    public static int runFastThrowSingletons() {
        int caught = 0;
        int[] arr = new int[2];
        for (int i = 0; i < 1200; i++) {
            try { caught += triggerNpe(null); } catch (NullPointerException e) { caught++; }
            try { caught += triggerAioobe(arr, 5); } catch (ArrayIndexOutOfBoundsException e) { caught++; }
            try { caught += triggerArith(10, 0); } catch (ArithmeticException e) { caught++; }
        }
        // Also hit catch-superclass / catch-Throwable / non-matching catch arm.
        for (int i = 0; i < 40; i++) {
            try {
                try { triggerNpe(null); } catch (IllegalArgumentException ignored) { caught -= 100; }
            } catch (RuntimeException e) {
                caught++;
            }
        }
        return caught;
    }

    // ---- 2. Large Object Space (LOS) allocations + cold negative array sizes + FailingInit ----
    public static byte[] allocLosByte(int n) { return new byte[n]; }
    public static int[] allocLosInt(int n) { return new int[n]; }
    public static long[] allocLosLong(int n) { return new long[n]; }
    public static Object[] allocLosObj(int n) { return new Object[n]; }
    public static String[] allocLosStr(int n) { return new String[n]; }
    public static int[] coldNegIntArr(int n) { return new int[n]; }
    public static String[] coldNegStrArr(int n) { return new String[n]; }
    public static FailingInit allocFailingInit() { return new FailingInit(); }

    public static int runLosAndAllocEdges() {
        int sum = 0;
        // Cold negative array allocations before AllocIc::READY
        try { coldNegIntArr(-1); } catch (NegativeArraySizeException e) { sum += 1; }
        try { coldNegStrArr(-2); } catch (NegativeArraySizeException e) { sum += 1; }
        try { allocFailingInit(); } catch (Throwable t) { sum += 1; }
        for (int i = 0; i < 30; i++) {
            sum += allocLosByte(20000).length > 0 ? 1 : 0;
            sum += allocLosInt(8192).length > 0 ? 1 : 0;
            sum += allocLosLong(4096).length > 0 ? 1 : 0;
            sum += allocLosObj(8192).length > 0 ? 1 : 0;
            sum += allocLosStr(8192).length > 0 ? 1 : 0;
        }
        // Warm negative allocations after AllocIc::READY
        try { allocLosInt(-3); } catch (NegativeArraySizeException e) { sum += 1; }
        try { allocLosStr(-4); } catch (NegativeArraySizeException e) { sum += 1; }
        return sum;
    }

    // ---- 3. Rich MethodHandle combinators & polymorphic invokeExact & VarHandle ----
    public static int addTwo(int a, int b) { return a + b; }
    public static int subTwo(int a, int b) { return a - b; }
    public static boolean isPositive(int a, int b) { return a > 0; }
    public static int doubleIt(int x) { return x * 2; }
    public static int combineAll(int i, long j, float f, double d, String s) {
        return i + (int) j + (int) f + (int) d + s.length();
    }
    public static int swDefault(int sel, int x) { return x - 1; }
    public static int swCase0(int sel, int x) { return x + 10; }
    public static int swCase1(int sel, int x) { return x + 20; }
    public static int swCase2(int sel, int x) { return x + 30; }

    private static int invokeConstInt(MethodHandle mh) throws Throwable {
        return (int) mh.invokeExact();
    }
    private static String invokeConstStr(MethodHandle mh) throws Throwable {
        return (String) mh.invokeExact();
    }
    private static int invokePolyVirtual(MethodHandle mh, PolyBase recv, int x) throws Throwable {
        return (int) mh.invokeExact(recv, x);
    }
    private static int invokeBinary(MethodHandle mh, int a, int b) throws Throwable {
        return (int) mh.invokeExact(a, b);
    }
    private static int invokeUnary(MethodHandle mh, int a) throws Throwable {
        return (int) mh.invokeExact(a);
    }

    public static int runMhCombinatorsAndVarHandles() throws Throwable {
        MethodHandles.Lookup l = MethodHandles.lookup();
        int total = 0;

        // Constant MethodHandles (hits FLAG_IS_CONSTANT in fast_jit/invoke.rs)
        MethodHandle cInt = MethodHandles.constant(int.class, 42);
        MethodHandle cStr = MethodHandles.constant(String.class, "hi");
        MethodHandle idInt = MethodHandles.identity(int.class);
        MethodHandle idStr = MethodHandles.identity(String.class);
        MethodHandle zLong = MethodHandles.zero(long.class);
        MethodHandle zDbl = MethodHandles.zero(double.class);
        MethodHandle emptyVoid = MethodHandles.empty(MethodType.methodType(void.class, int.class));

        // GuardWithTest (hits selectAlternative, profileBoolean, isCompileConstant, CountingWrapper)
        MethodHandle testMh = l.findStatic(Wave5Suite.class, "isPositive",
            MethodType.methodType(boolean.class, int.class, int.class));
        MethodHandle addMh = l.findStatic(Wave5Suite.class, "addTwo",
            MethodType.methodType(int.class, int.class, int.class));
        MethodHandle subMh = l.findStatic(Wave5Suite.class, "subTwo",
            MethodType.methodType(int.class, int.class, int.class));
        MethodHandle gwt = MethodHandles.guardWithTest(testMh, addMh, subMh);

        // TableSwitch (hits TABLE_SWITCH intrinsic + lower_table_switch)
        MethodType swMt = MethodType.methodType(int.class, int.class, int.class);
        MethodHandle sw = MethodHandles.tableSwitch(
            l.findStatic(Wave5Suite.class, "swDefault", swMt),
            l.findStatic(Wave5Suite.class, "swCase0", swMt),
            l.findStatic(Wave5Suite.class, "swCase1", swMt),
            l.findStatic(Wave5Suite.class, "swCase2", swMt)
        );

        // insertArguments (I, J, F, D, L species), dropArguments, permuteArguments, filterArguments,
        // foldArguments, filterReturnValue, explicitCastArguments
        MethodHandle comb = l.findStatic(Wave5Suite.class, "combineAll",
            MethodType.methodType(int.class, int.class, long.class, float.class, double.class, String.class));
        MethodHandle boundAll = MethodHandles.insertArguments(comb, 1, 2L, 3.0f, 4.0, "abc");
        MethodHandle dropped = MethodHandles.dropArguments(boundAll, 1, int.class);
        MethodHandle permuted = MethodHandles.permuteArguments(
            addMh, MethodType.methodType(int.class, int.class, int.class), 1, 0);
        MethodHandle dblMh = l.findStatic(Wave5Suite.class, "doubleIt",
            MethodType.methodType(int.class, int.class));
        MethodHandle filtered = MethodHandles.filterArguments(addMh, 0, dblMh);
        MethodHandle folded = MethodHandles.foldArguments(addMh, dblMh);
        MethodHandle retFiltered = MethodHandles.filterReturnValue(addMh, dblMh);
        MethodHandle castMh = MethodHandles.explicitCastArguments(
            idStr, MethodType.methodType(Object.class, Object.class));

        // Array MethodHandles
        MethodHandle arrCtor = MethodHandles.arrayConstructor(int[].class);
        MethodHandle arrLen = MethodHandles.arrayLength(int[].class);
        MethodHandle arrGet = MethodHandles.arrayElementGetter(int[].class);
        MethodHandle arrSet = MethodHandles.arrayElementSetter(int[].class);
        MethodHandle sArrGet = MethodHandles.arrayElementGetter(String[].class);
        MethodHandle sArrSet = MethodHandles.arrayElementSetter(String[].class);

        // Virtual MH invoked polymorphically with 3 receiver subclasses + null receiver!
        MethodHandle virtMh = l.findVirtual(PolyBase.class, "op",
            MethodType.methodType(int.class, int.class));
        PolyBase[] polys = new PolyBase[] { new PolyA(), new PolyB(), new PolyC() };

        // Static DMH on uninitialized class LazyMhTarget -> first call runs <clinit>, subsequent compile fast!
        MethodHandle sGetI = l.findStaticGetter(LazyMhTarget.class, "S_INT", int.class);
        MethodHandle sSetI = l.findStaticSetter(LazyMhTarget.class, "S_INT", int.class);
        MethodHandle sGetJ = l.findStaticGetter(LazyMhTarget.class, "S_LONG", long.class);
        MethodHandle sGetF = l.findStaticGetter(LazyMhTarget.class, "S_FLOAT", float.class);
        MethodHandle sGetD = l.findStaticGetter(LazyMhTarget.class, "S_DOUBLE", double.class);
        MethodHandle sGetS = l.findStaticGetter(LazyMhTarget.class, "S_STR", String.class);

        // Instance DMH getters/setters (including volatile field)
        MethodHandle iGetI = l.findGetter(LazyMhTarget.class, "iField", int.class);
        MethodHandle iSetI = l.findSetter(LazyMhTarget.class, "iField", int.class);
        MethodHandle iGetV = l.findGetter(LazyMhTarget.class, "vField", int.class);
        MethodHandle iSetV = l.findSetter(LazyMhTarget.class, "vField", int.class);
        MethodHandle iGetJ = l.findGetter(LazyMhTarget.class, "jField", long.class);
        MethodHandle iGetF = l.findGetter(LazyMhTarget.class, "fField", float.class);
        MethodHandle iGetD = l.findGetter(LazyMhTarget.class, "dField", double.class);
        MethodHandle iGetS = l.findGetter(LazyMhTarget.class, "sField", String.class);
        LazyMhTarget tgt = new LazyMhTarget();

        // VarHandles (field, static, volatile, CAS, getAndAdd, array element)
        VarHandle vhV = l.findVarHandle(LazyMhTarget.class, "vField", int.class);
        VarHandle vhVJ = l.findVarHandle(LazyMhTarget.class, "vjField", long.class);
        VarHandle vhVS = l.findVarHandle(LazyMhTarget.class, "vsField", String.class);
        VarHandle vhStatic = l.findStaticVarHandle(LazyMhTarget.class, "S_INT", int.class);
        VarHandle vhIntArr = MethodHandles.arrayElementVarHandle(int[].class);
        VarHandle vhStrArr = MethodHandles.arrayElementVarHandle(String[].class);
        int[] iArr = (int[]) arrCtor.invokeExact(4);
        String[] sArr = new String[] { "a", "b" };

        for (int i = 0; i < 80; i++) {
            total += invokeConstInt(cInt);
            total += invokeConstStr(cStr).length();
            total += (int) idInt.invokeExact(i);
            total += ((String) idStr.invokeExact("x")).length();
            total += (int) (long) zLong.invokeExact();
            total += (int) (double) zDbl.invokeExact();
            emptyVoid.invokeExact(i);

            total += invokeBinary(gwt, (i & 1) == 0 ? 5 : -5, 3);
            total += invokeBinary(sw, (i % 5) - 1, 7);
            total += invokeUnary(boundAll, i);
            total += invokeBinary(dropped, i, 9);
            total += invokeBinary(permuted, i, 2);
            total += invokeBinary(filtered, i, 3);
            total += invokeUnary(folded, i);
            total += invokeBinary(retFiltered, i, 4);
            Object castRes = castMh.invokeExact((Object) "ok");
            total += ((String) castRes).length();

            arrSet.invokeExact(iArr, i & 3, i);
            total += (int) arrGet.invokeExact(iArr, i & 3);
            total += (int) arrLen.invokeExact(iArr);
            sArrSet.invokeExact(sArr, i & 1, "z");
            total += ((String) sArrGet.invokeExact(sArr, i & 1)).length();

            total += invokePolyVirtual(virtMh, polys[i % 3], i);

            sSetI.invokeExact(15 + (i & 7));
            total += (int) sGetI.invokeExact();
            total += (int) (long) sGetJ.invokeExact();
            total += (int) (float) sGetF.invokeExact();
            total += (int) (double) sGetD.invokeExact();
            total += ((String) sGetS.invokeExact()).length();

            iSetI.invokeExact(tgt, i);
            iSetV.invokeExact(tgt, i + 1);
            total += (int) iGetI.invokeExact(tgt) + (int) iGetV.invokeExact(tgt);
            total += (int) (long) iGetJ.invokeExact(tgt)
                + (int) (float) iGetF.invokeExact(tgt)
                + (int) (double) iGetD.invokeExact(tgt)
                + ((String) iGetS.invokeExact(tgt)).length();

            vhV.setVolatile(tgt, i);
            total += (int) vhV.getVolatile(tgt);
            if (vhV.compareAndSet(tgt, i, i + 2)) { total++; }
            total += (int) vhV.getAndAdd(tgt, 1);
            vhVJ.setVolatile(tgt, (long) i);
            total += (int) (long) vhVJ.getVolatile(tgt);
            vhVS.setVolatile(tgt, "v");
            total += ((String) vhVS.getVolatile(tgt)).length();
            total += (int) vhStatic.get();
            vhIntArr.set(iArr, 0, i);
            total += (int) vhIntArr.get(iArr, 0);
            vhStrArr.set(sArr, 0, "q");
            total += ((String) vhStrArr.get(sArr, 0)).length();
        }
        // Null receiver on polymorphic virtual MH (hits FLAG_NULL_CHECK_ARG0 -> break -> NPE)
        try { invokePolyVirtual(virtMh, null, 1); } catch (NullPointerException e) { total += 1; }

        // String concat + capturing lambdas (0, 1, 2, 3 captures) hot in JIT
        for (int i = 0; i < 60; i++) {
            final int c1 = i;
            final long c2 = i * 2L;
            final String c3 = "s" + i + "," + c2 + "," + (i * 0.5f) + "," + (i * 0.25) + "," + ((i & 1) == 0);
            IfaceOp l0 = x -> x + 1;
            IfaceOp l1 = x -> x + c1;
            IfaceOp l2 = x -> x + c1 + (int) c2;
            IfaceOp l3 = x -> x + c1 + (int) c2 + c3.length();
            total += l0.apply(1) + l1.apply(2) + l2.apply(3) + l3.apply(4);
        }
        return total;
    }

    // ---- 4. Stack fast-dispatch coverage (try/catch forces stack fast-dispatch in interpreted mode!) ----
    public static int runStackFastDispatch() {
        int acc = 0;
        LazyMhTarget t = new LazyMhTarget();
        IfaceOp iface = new IfaceImpl();
        Object lock = new Object();
        try {
            // newarray across all 8 primitive types + negative count
            boolean[] za = new boolean[2]; za[0] = true; acc += za.length;
            byte[] ba = new byte[2]; ba[0] = 1; acc += ba.length;
            char[] ca = new char[2]; ca[0] = 'A'; acc += ca.length;
            short[] sa = new short[2]; sa[0] = 2; acc += sa.length;
            int[] ia = new int[2]; ia[0] = 3; acc += ia.length;
            long[] ja = new long[2]; ja[0] = 4L; acc += ja.length;
            float[] fa = new float[2]; fa[0] = 1.0f; acc += fa.length;
            double[] da = new double[2]; da[0] = 2.0; acc += da.length;
            String[] oa = new String[2]; oa[0] = "ok"; acc += oa.length;

            try { int[] bad = new int[-1]; acc += bad.length; } catch (NegativeArraySizeException e) { acc++; }
            try { String[] bad = new String[-1]; acc += bad.length; } catch (NegativeArraySizeException e) { acc++; }

            // checkcast + instanceof (null, positive, negative across final/interface/array)
            Object oStr = "hello";
            Object oNull = null;
            Object oInt = Integer.valueOf(5);
            acc += ((String) oStr).length();
            acc += ((String) oNull) == null ? 1 : 0;
            try { acc += ((String) oInt).length(); } catch (ClassCastException e) { acc++; }
            acc += (oNull instanceof String) ? 10 : 1;
            acc += (oStr instanceof String) ? 1 : 0;
            acc += (oStr instanceof Comparable) ? 1 : 0;
            acc += (oInt instanceof String) ? 10 : 1;
            acc += (ia instanceof int[]) ? 1 : 0;

            // ldc String & Class (cold miss + cached hit)
            for (int k = 0; k < 3; k++) {
                String lit = "fast_dispatch_cached_str";
                Class<?> cls = LazyMhTarget.class;
                acc += lit.length() + cls.getName().length();
            }

            // getfield/putfield/getstatic/putstatic + null NPE
            t.iField = 11; t.jField = 12L; t.fField = 1.0f; t.dField = 2.0; t.sField = "s";
            LazyMhTarget.S_INT = 21; LazyMhTarget.S_LONG = 22L;
            acc += t.iField + (int) t.jField + (int) t.fField + (int) t.dField + t.sField.length();
            acc += LazyMhTarget.S_INT + (int) LazyMhTarget.S_LONG;
            LazyMhTarget nullT = null;
            try { acc += nullT.iField; } catch (NullPointerException e) { acc++; }
            try { nullT.iField = 5; } catch (NullPointerException e) { acc++; }

            // invokestatic / invokespecial / invokevirtual / invokeinterface + null receiver
            acc += addTwo(3, 4);
            acc += new PolyA().op(5);
            acc += iface.apply(6);
            PolyBase nullPoly = null;
            try { acc += nullPoly.op(1); } catch (NullPointerException e) { acc++; }
            IfaceOp nullIf = null;
            try { acc += nullIf.apply(1); } catch (NullPointerException e) { acc++; }

            // monitorenter / monitorexit (uncontended + nested + null NPE)
            synchronized (lock) {
                synchronized (lock) {
                    acc += 5;
                }
            }
            Object nullLock = null;
            try {
                synchronized (nullLock) { acc += 99; }
            } catch (NullPointerException e) { acc++; }

            // explicit athrow (non-null and null)
            try { throw new IllegalStateException("boom"); } catch (IllegalStateException e) { acc++; }
            RuntimeException nullExc = null;
            try { throw nullExc; } catch (NullPointerException e) { acc++; }
        } catch (Throwable unexpected) {
            throw new RuntimeException(unexpected);
        }
        return acc;
    }

    // ---- 5. Reg-VM DMH field accessors & virtual/interface/special invokeExact (NO try/catch!) ----
    private static int regDmhGetI(MethodHandle mh, LazyMhTarget t) throws Throwable { return (int) mh.invokeExact(t); }
    private static long regDmhGetJ(MethodHandle mh, LazyMhTarget t) throws Throwable { return (long) mh.invokeExact(t); }
    private static float regDmhGetF(MethodHandle mh, LazyMhTarget t) throws Throwable { return (float) mh.invokeExact(t); }
    private static double regDmhGetD(MethodHandle mh, LazyMhTarget t) throws Throwable { return (double) mh.invokeExact(t); }
    private static String regDmhGetS(MethodHandle mh, LazyMhTarget t) throws Throwable { return (String) mh.invokeExact(t); }
    private static int regDmhSGetI(MethodHandle mh) throws Throwable { return (int) mh.invokeExact(); }
    private static long regDmhSGetJ(MethodHandle mh) throws Throwable { return (long) mh.invokeExact(); }
    private static float regDmhSGetF(MethodHandle mh) throws Throwable { return (float) mh.invokeExact(); }
    private static double regDmhSGetD(MethodHandle mh) throws Throwable { return (double) mh.invokeExact(); }
    private static String regDmhSGetS(MethodHandle mh) throws Throwable { return (String) mh.invokeExact(); }
    private static int regDmhSpec(MethodHandle mh, SpecialSub s, int x) throws Throwable { return (int) mh.invokeExact(s, x); }
    private static int regDmhIface(MethodHandle mh, IfaceOp op, int x) throws Throwable { return (int) mh.invokeExact(op, x); }

    public static int runRegVmDmhAccessors() throws Throwable {
        MethodHandles.Lookup l = MethodHandles.lookup();
        LazyMhTarget t = new LazyMhTarget();
        int acc = 0;
        MethodHandle gI = l.findGetter(LazyMhTarget.class, "iField", int.class);
        MethodHandle gJ = l.findGetter(LazyMhTarget.class, "jField", long.class);
        MethodHandle gF = l.findGetter(LazyMhTarget.class, "fField", float.class);
        MethodHandle gD = l.findGetter(LazyMhTarget.class, "dField", double.class);
        MethodHandle gS = l.findGetter(LazyMhTarget.class, "sField", String.class);
        MethodHandle sgI = l.findStaticGetter(LazyMhTarget.class, "S_INT", int.class);
        MethodHandle sgJ = l.findStaticGetter(LazyMhTarget.class, "S_LONG", long.class);
        MethodHandle sgF = l.findStaticGetter(LazyMhTarget.class, "S_FLOAT", float.class);
        MethodHandle sgD = l.findStaticGetter(LazyMhTarget.class, "S_DOUBLE", double.class);
        MethodHandle sgS = l.findStaticGetter(LazyMhTarget.class, "S_STR", String.class);
        MethodHandle spMh = SpecialSub.findSpec();
        MethodHandle ifMh = l.findVirtual(IfaceOp.class, "apply", MethodType.methodType(int.class, int.class));
        SpecialSub sub = new SpecialSub();
        IfaceOp op = new IfaceImpl();
        for (int i = 0; i < 6; i++) {
            acc += regDmhGetI(gI, t) + (int) regDmhGetJ(gJ, t) + (int) regDmhGetF(gF, t)
                + (int) regDmhGetD(gD, t) + regDmhGetS(gS, t).length();
            acc += regDmhSGetI(sgI) + (int) regDmhSGetJ(sgJ) + (int) regDmhSGetF(sgF)
                + (int) regDmhSGetD(sgD) + regDmhSGetS(sgS).length();
            acc += regDmhSpec(spMh, sub, i);
            acc += regDmhIface(ifMh, op, i);
        }
        try { regDmhGetI(gI, null); } catch (NullPointerException e) { acc++; }
        try { regDmhSpec(spMh, null, 1); } catch (NullPointerException e) { acc++; }
        try { regDmhIface(ifMh, null, 1); } catch (NullPointerException e) { acc++; }
        return acc;
    }
}
"#;

fn compile_wave5_fixture() -> Result<PathBuf> {
    static DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
    let mut guard = DIR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(dir) = guard.as_ref() {
        return Ok(dir.clone());
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let base = root.join(format!("../target/vm-wave5-cov-{}", std::process::id()));
    let src_dir = base.join("src");
    let cls_dir = base.join("classes");
    fs::create_dir_all(&src_dir)?;
    fs::create_dir_all(&cls_dir)?;
    let java_file = src_dir.join("Wave5Suite.java");
    fs::write(&java_file, JAVA_WAVE5_SUITE)?;
    let home = common::java::home(JAVA_25_VERSION)?;
    let output = common::java::compile_sources(
        &home,
        &src_dir,
        &cls_dir,
        &[java_file],
        &[],
        None,
        false,
        Duration::from_secs(60),
    )?;
    assert!(
        output.success(),
        "javac Wave5Suite failed:\nstdout: {}\nstderr: {}",
        output.stdout,
        output.stderr
    );
    *guard = Some(cls_dir.clone());
    Ok(cls_dir)
}

fn crc32_store(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn build_store_jar(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut central = Vec::new();
    for &(name, data) in entries {
        let name_bytes = name.as_bytes();
        let crc = crc32_store(data);
        let len = u32::try_from(data.len()).unwrap_or(0);
        let name_len = u16::try_from(name_bytes.len()).unwrap_or(0);
        let local_off = u32::try_from(buf.len()).unwrap_or(0);

        buf.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        buf.extend_from_slice(&20u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&crc.to_le_bytes());
        buf.extend_from_slice(&len.to_le_bytes());
        buf.extend_from_slice(&len.to_le_bytes());
        buf.extend_from_slice(&name_len.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(name_bytes);
        buf.extend_from_slice(data);

        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&len.to_le_bytes());
        central.extend_from_slice(&len.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&local_off.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }
    let cd_off = u32::try_from(buf.len()).unwrap_or(0);
    let cd_len = u32::try_from(central.len()).unwrap_or(0);
    let count = u16::try_from(entries.len()).unwrap_or(0);
    buf.extend_from_slice(&central);
    buf.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&count.to_le_bytes());
    buf.extend_from_slice(&count.to_le_bytes());
    buf.extend_from_slice(&cd_len.to_le_bytes());
    buf.extend_from_slice(&cd_off.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf
}

#[test]
fn fast_jit_mh_combinators_los_alloc_fast_throw_and_poly_mh_dispatch() -> Result<()> {
    let classes = compile_wave5_fixture()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let gc = GarbageCollector::with_config(
            Configuration::builder()
                .max_heap_bytes(128 * 1024 * 1024)
                .threads(2)
                .build(),
        );
        let config = ConfigurationBuilder::new()
            .garbage_collector(gc)
            .java_version(JAVA_25_VERSION)
            .class_path(ClassPath::from(std::slice::from_ref(&classes)))
            .verify_mode(VerifyMode::None)
            .batch_compilation(true)
            .build()?;
        let vm = VM::new(config).await?;

        let fast_throw_cnt = vm
            .try_invoke("Wave5Suite", "runFastThrowSingletons()I", &[] as &[Value])
            .await?
            .as_i32()?;
        assert!(fast_throw_cnt >= 3640);

        let los_cnt = vm
            .try_invoke("Wave5Suite", "runLosAndAllocEdges()I", &[] as &[Value])
            .await?
            .as_i32()?;
        assert!(los_cnt >= 150);

        let mh_cnt = vm
            .try_invoke(
                "Wave5Suite",
                "runMhCombinatorsAndVarHandles()I",
                &[] as &[Value],
            )
            .await?
            .as_i32()?;
        assert!(mh_cnt > 0);
        Ok(())
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "end-to-end fixture compiling a modular JAR, runnable manifest JAR, and stack fast-dispatch suite"
)]
#[test]
fn module_path_services_jar_manifest_and_stack_fast_dispatch_coverage() -> Result<()> {
    let classes = compile_wave5_fixture()?;
    let tmp = tempfile::tempdir()?;
    let mod_src = tmp.path().join("mod_src");
    let mod_cls = tmp.path().join("mod_cls");
    let mod_dir = tmp.path().join("mods");
    fs::create_dir_all(mod_src.join("covpkg"))?;
    fs::create_dir_all(&mod_cls)?;
    fs::create_dir_all(&mod_dir)?;

    let mod_info_java = mod_src.join("module-info.java");
    fs::write(
        &mod_info_java,
        "module cov.demo {\n    exports covpkg;\n    uses java.lang.Runnable;\n    provides java.lang.Runnable with covpkg.DemoSvc;\n}\n",
    )?;
    let svc_java = mod_src.join("covpkg").join("DemoSvc.java");
    fs::write(
        &svc_java,
        "package covpkg;\nimport java.util.ServiceLoader;\npublic class DemoSvc implements Runnable {\n    public static int ran = 0;\n    public DemoSvc() {}\n    @Override public void run() { ran++; }\n    public static int runServices() throws Throwable {\n        for (Runnable r : ServiceLoader.load(Runnable.class)) { r.run(); }\n        Module m = DemoSvc.class.getModule();\n        Class<?> c = Class.forName(m, \"covpkg.DemoSvc\");\n        return ran + (c == DemoSvc.class ? 10 : 0);\n    }\n    public static void main(String[] args) { ran += 100; }\n}\n",
    )?;
    let home = common::java::home(JAVA_25_VERSION)?;
    let out = common::java::compile_sources(
        &home,
        &mod_src,
        &mod_cls,
        &[mod_info_java, svc_java],
        &[],
        None,
        false,
        Duration::from_secs(60),
    )?;
    assert!(
        out.success(),
        "javac cov.demo failed:\nstdout: {}\nstderr: {}",
        out.stdout,
        out.stderr
    );

    let mod_info_bytes = fs::read(mod_cls.join("module-info.class"))?;
    let svc_bytes = fs::read(mod_cls.join("covpkg").join("DemoSvc.class"))?;
    let mod_jar = mod_dir.join("cov-demo.jar");
    fs::write(
        &mod_jar,
        build_store_jar(&[
            ("module-info.class", &mod_info_bytes),
            ("covpkg/DemoSvc.class", &svc_bytes),
        ]),
    )?;

    // Also build a runnable JAR with Manifest `Main-Class` and `Class-Path` to cover
    // `apply_jar_manifest_attributes` in `vm/bootstrap.rs`.
    let extra_jar = tmp.path().join("extra.jar");
    fs::write(
        &extra_jar,
        build_store_jar(&[("covpkg/DemoSvc.class", &svc_bytes)]),
    )?;
    let main_jar = tmp.path().join("app.jar");
    let manifest =
        b"Manifest-Version: 1.0\r\nMain-Class: covpkg.DemoSvc\r\nClass-Path: extra.jar\r\n\r\n";
    fs::write(
        &main_jar,
        build_store_jar(&[
            ("META-INF/MANIFEST.MF", manifest),
            ("covpkg/DemoSvc.class", &svc_bytes),
        ]),
    )?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        // 1. Module path + ServiceLoader + BuiltinClassLoader.loadModule (`vm/bootstrap.rs`)
        {
            let config = ConfigurationBuilder::new()
                .java_version(JAVA_25_VERSION)
                .add_module_path(mod_dir)
                .add_module("cov.demo")
                .interpreted(true)
                .build()?;
            let vm = VM::new(config).await?;
            let res = vm
                .try_invoke("covpkg.DemoSvc", "runServices()I", &[] as &[Value])
                .await?
                .as_i32()?;
            assert!(res >= 11);
        }

        // 2. Runnable JAR manifest (`Main-Class` + `Class-Path`) -> `invoke_main`
        {
            let config = ConfigurationBuilder::new()
                .java_version(JAVA_25_VERSION)
                .jar(main_jar)
                .interpreted(true)
                .build()?;
            let vm = VM::new(config).await?;
            let _ = vm.invoke_main(&[] as &[&str]).await?;
        }

        // 3. Stack fast-dispatch (`frame/fast_dispatch/{,ops,cold}.rs`) + Reg-VM DMH field accessors
        {
            let config = ConfigurationBuilder::new()
                .java_version(JAVA_25_VERSION)
                .class_path(ClassPath::from(std::slice::from_ref(&classes)))
                .verify_mode(VerifyMode::None)
                .interpreted(true)
                .build()?;
            let vm = VM::new(config).await?;
            let fd = vm
                .try_invoke("Wave5Suite", "runStackFastDispatch()I", &[] as &[Value])
                .await?
                .as_i32()?;
            assert!(fd > 0);
            let reg_dmh = vm
                .try_invoke("Wave5Suite", "runRegVmDmhAccessors()I", &[] as &[Value])
                .await?
                .as_i32()?;
            assert!(reg_dmh > 0);
        }
        Ok(())
    })
}

const JAVA_INDY_BSM_HOST: &str = r#"
import java.lang.invoke.*;

public class IndyBsmHost {
    public static class IndyBox {
        public final int value;
        public IndyBox(int value) { this.value = value; }
    }

    public static final class CustomCs extends MutableCallSite {
        public CustomCs(MethodHandle target) { super(target); }
    }

    public static MutableCallSite mutSite;
    public static VolatileCallSite volSite;
    public static CustomCs customSite;

    public static int inc(int x) { return x + 1; }
    public static int add10(int x) { return x + 10; }
    public static int add20(int x) { return x + 20; }
    public static boolean isPos(int x) { return x > 0; }

    public static CallSite bsmCtor(MethodHandles.Lookup l, String n, MethodType t) throws Throwable {
        MethodHandle mh = l.findConstructor(IndyBox.class, MethodType.methodType(void.class, int.class));
        return new ConstantCallSite(mh);
    }
    public static CallSite bsmStatic(MethodHandles.Lookup l, String n, MethodType t) throws Throwable {
        return new ConstantCallSite(l.findStatic(IndyBsmHost.class, "inc", t));
    }
    public static CallSite bsmIntrinsic(MethodHandles.Lookup l, String n, MethodType t) throws Throwable {
        return new ConstantCallSite(l.findStatic(Math.class, "abs", t));
    }
    public static CallSite bsmVirtual(MethodHandles.Lookup l, String n, MethodType t) throws Throwable {
        return new ConstantCallSite(l.findVirtual(String.class, "length", MethodType.methodType(int.class)));
    }
    public static CallSite bsmThunk(MethodHandles.Lookup l, String n, MethodType t) throws Throwable {
        MethodHandle test = l.findStatic(IndyBsmHost.class, "isPos", MethodType.methodType(boolean.class, int.class));
        MethodHandle tMh = l.findStatic(IndyBsmHost.class, "add10", t);
        MethodHandle fMh = l.findStatic(IndyBsmHost.class, "add20", t);
        return new ConstantCallSite(MethodHandles.guardWithTest(test, tMh, fMh));
    }
    public static CallSite bsmConstInt(MethodHandles.Lookup l, String n, MethodType t) {
        return new ConstantCallSite(MethodHandles.constant(int.class, 77));
    }
    public static CallSite bsmConstStr(MethodHandles.Lookup l, String n, MethodType t) {
        return new ConstantCallSite(MethodHandles.constant(String.class, "indy_const"));
    }
    public static CallSite bsmMutable(MethodHandles.Lookup l, String n, MethodType t) throws Throwable {
        mutSite = new MutableCallSite(l.findStatic(IndyBsmHost.class, "inc", t));
        return mutSite;
    }
    public static CallSite bsmVolatile(MethodHandles.Lookup l, String n, MethodType t) throws Throwable {
        volSite = new VolatileCallSite(l.findStatic(IndyBsmHost.class, "inc", t));
        return volSite;
    }
    public static CallSite bsmCustom(MethodHandles.Lookup l, String n, MethodType t) throws Throwable {
        customSite = new CustomCs(l.findStatic(IndyBsmHost.class, "inc", t));
        return customSite;
    }
    public static void swapTargets() throws Throwable {
        MethodHandles.Lookup l = MethodHandles.lookup();
        MethodType mt = MethodType.methodType(int.class, int.class);
        MethodHandle a10 = l.findStatic(IndyBsmHost.class, "add10", mt);
        MethodHandle a20 = l.findStatic(IndyBsmHost.class, "add20", mt);
        mutSite.setTarget(a10);
        volSite.setTarget(a20);
        customSite.setTarget(a10);
    }
    public static int condyInt(MethodHandles.Lookup l, String n, Class<?> t) { return 314; }
    public static String condyStr(MethodHandles.Lookup l, String n, Class<?> t) { return "condy_ok"; }
}
"#;

#[expect(
    clippy::too_many_lines,
    reason = "builds synthetic class with all 11 indy and condy call-site flavors for Fast-JIT"
)]
fn build_indy_fast_shapes_class() -> Result<Vec<u8>> {
    use ristretto_classfile::attributes::{Attribute, BootstrapMethod, Instruction};
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, ConstantPool, JAVA_11, Method, MethodAccessFlags,
        ReferenceKind,
    };

    let mut cp = ConstantPool::new();
    let this_cls = cp.add_class("IndyFastShapes")?;
    let super_cls = cp.add_class("java/lang/Object")?;
    let host_cls = cp.add_class("IndyBsmHost")?;
    let code_name = cp.add_utf8("Code")?;
    let bsm_attr_name = cp.add_utf8("BootstrapMethods")?;
    let cs_bsm_desc = "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;";
    let condy_int_desc =
        "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/Class;)I";
    let condy_str_desc = "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/String;";

    let mut bsms = Vec::new();
    let mut add_bsm = |name: &str, desc: &str| -> Result<u16> {
        let mref = cp.add_method_ref(host_cls, name, desc)?;
        let mh = cp.add_method_handle(ReferenceKind::InvokeStatic, mref)?;
        let idx = u16::try_from(bsms.len())?;
        bsms.push(BootstrapMethod {
            bootstrap_method_ref: mh,
            arguments: Vec::new(),
        });
        Ok(idx)
    };

    let b_ctor = add_bsm("bsmCtor", cs_bsm_desc)?;
    let b_static = add_bsm("bsmStatic", cs_bsm_desc)?;
    let b_intr = add_bsm("bsmIntrinsic", cs_bsm_desc)?;
    let b_virt = add_bsm("bsmVirtual", cs_bsm_desc)?;
    let b_thunk = add_bsm("bsmThunk", cs_bsm_desc)?;
    let bsm_const_int = add_bsm("bsmConstInt", cs_bsm_desc)?;
    let bsm_const_str = add_bsm("bsmConstStr", cs_bsm_desc)?;
    let b_mut = add_bsm("bsmMutable", cs_bsm_desc)?;
    let b_vol = add_bsm("bsmVolatile", cs_bsm_desc)?;
    let b_cust = add_bsm("bsmCustom", cs_bsm_desc)?;
    let b_condy_i = add_bsm("condyInt", condy_int_desc)?;
    let b_condy_s = add_bsm("condyStr", condy_str_desc)?;

    let i_ctor = cp.add_invoke_dynamic(b_ctor, "mk", "(I)LIndyBsmHost$IndyBox;")?;
    let i_static = cp.add_invoke_dynamic(b_static, "st", "(I)I")?;
    let i_intr = cp.add_invoke_dynamic(b_intr, "ab", "(I)I")?;
    let i_virt = cp.add_invoke_dynamic(b_virt, "ln", "(Ljava/lang/String;)I")?;
    let i_thunk = cp.add_invoke_dynamic(b_thunk, "th", "(I)I")?;
    let indy_const_int = cp.add_invoke_dynamic(bsm_const_int, "ci", "()I")?;
    let indy_const_str = cp.add_invoke_dynamic(bsm_const_str, "cs", "()Ljava/lang/String;")?;
    let i_mut = cp.add_invoke_dynamic(b_mut, "mu", "(I)I")?;
    let i_vol = cp.add_invoke_dynamic(b_vol, "vo", "(I)I")?;
    let i_cust = cp.add_invoke_dynamic(b_cust, "cu", "(I)I")?;
    let d_int = cp.add_dynamic(b_condy_i, "di", "I")?;
    let d_str = cp.add_dynamic(b_condy_s, "ds", "Ljava/lang/String;")?;

    let mut mk_method = |name: &str, desc: &str, code: Vec<Instruction>| -> Result<Method> {
        Ok(Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: cp.add_utf8(name)?,
            descriptor_index: cp.add_utf8(desc)?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 4,
                max_locals: 4,
                code,
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        })
    };

    let methods = vec![
        mk_method(
            "callCtor",
            "(I)LIndyBsmHost$IndyBox;",
            vec![
                Instruction::Iload_0,
                Instruction::Invokedynamic(i_ctor),
                Instruction::Areturn,
            ],
        )?,
        mk_method(
            "callStatic",
            "(I)I",
            vec![
                Instruction::Iload_0,
                Instruction::Invokedynamic(i_static),
                Instruction::Ireturn,
            ],
        )?,
        mk_method(
            "callIntrinsic",
            "(I)I",
            vec![
                Instruction::Iload_0,
                Instruction::Invokedynamic(i_intr),
                Instruction::Ireturn,
            ],
        )?,
        mk_method(
            "callVirtual",
            "(Ljava/lang/String;)I",
            vec![
                Instruction::Aload_0,
                Instruction::Invokedynamic(i_virt),
                Instruction::Ireturn,
            ],
        )?,
        mk_method(
            "callThunk",
            "(I)I",
            vec![
                Instruction::Iload_0,
                Instruction::Invokedynamic(i_thunk),
                Instruction::Ireturn,
            ],
        )?,
        mk_method(
            "callConstInt",
            "()I",
            vec![
                Instruction::Invokedynamic(indy_const_int),
                Instruction::Ireturn,
            ],
        )?,
        mk_method(
            "callConstStr",
            "()Ljava/lang/String;",
            vec![
                Instruction::Invokedynamic(indy_const_str),
                Instruction::Areturn,
            ],
        )?,
        mk_method(
            "callMutable",
            "(I)I",
            vec![
                Instruction::Iload_0,
                Instruction::Invokedynamic(i_mut),
                Instruction::Ireturn,
            ],
        )?,
        mk_method(
            "callVolatile",
            "(I)I",
            vec![
                Instruction::Iload_0,
                Instruction::Invokedynamic(i_vol),
                Instruction::Ireturn,
            ],
        )?,
        mk_method(
            "callCustom",
            "(I)I",
            vec![
                Instruction::Iload_0,
                Instruction::Invokedynamic(i_cust),
                Instruction::Ireturn,
            ],
        )?,
        mk_method(
            "callCondyInt",
            "()I",
            vec![Instruction::Ldc_w(d_int), Instruction::Ireturn],
        )?,
        mk_method(
            "callCondyStr",
            "()Ljava/lang/String;",
            vec![Instruction::Ldc_w(d_str), Instruction::Areturn],
        )?,
    ];

    let cf = ClassFile {
        version: JAVA_11,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        this_class: this_cls,
        super_class: super_cls,
        methods,
        attributes: vec![Attribute::BootstrapMethods {
            name_index: bsm_attr_name,
            methods: bsms,
        }],
        ..Default::default()
    };
    let mut bytes = Vec::new();
    cf.to_bytes(&mut bytes)?;
    Ok(bytes)
}

#[expect(
    clippy::too_many_lines,
    reason = "exercises all 12 Fast-JIT invokedynamic and condy call-site paths end-to-end"
)]
#[test]
fn fast_jit_invokedynamic_all_callsite_shapes_coverage() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let src_dir = tmp.path().join("src");
    let cls_dir = tmp.path().join("classes");
    fs::create_dir_all(&src_dir)?;
    fs::create_dir_all(&cls_dir)?;
    let host_java = src_dir.join("IndyBsmHost.java");
    fs::write(&host_java, JAVA_INDY_BSM_HOST)?;
    let home = common::java::home(JAVA_25_VERSION)?;
    let out = common::java::compile_sources(
        &home,
        &src_dir,
        &cls_dir,
        &[host_java],
        &[],
        None,
        false,
        Duration::from_secs(60),
    )?;
    assert!(
        out.success(),
        "javac IndyBsmHost failed:\nstdout: {}\nstderr: {}",
        out.stdout,
        out.stderr
    );
    fs::write(
        cls_dir.join("IndyFastShapes.class"),
        build_indy_fast_shapes_class()?,
    )?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let config = ConfigurationBuilder::new()
            .java_version(JAVA_25_VERSION)
            .class_path(ClassPath::from(std::slice::from_ref(&cls_dir)))
            .verify_mode(VerifyMode::None)
            .batch_compilation(true)
            .build()?;
        let vm = VM::new(config).await?;
        let hello = vm
            .try_invoke(
                "IndyFastShapes",
                "callConstStr()Ljava/lang/String;",
                &[] as &[Value],
            )
            .await?;

        // Drive every method past Tier-1 compile & IC population (including call #1 & #2 for SyntheticThunk).
        for iter in 0..40i32 {
            let b = vm
                .try_invoke(
                    "IndyFastShapes",
                    "callCtor(I)LIndyBsmHost$IndyBox;",
                    &[Value::Int(iter)],
                )
                .await?;
            assert_eq!(b.as_object_ref()?.value("value")?.as_i32()?, iter);
            assert_eq!(
                vm.try_invoke("IndyFastShapes", "callStatic(I)I", &[Value::Int(iter)])
                    .await?
                    .as_i32()?,
                iter + 1
            );
            assert_eq!(
                vm.try_invoke("IndyFastShapes", "callIntrinsic(I)I", &[Value::Int(-iter)])
                    .await?
                    .as_i32()?,
                iter
            );
            assert_eq!(
                vm.try_invoke(
                    "IndyFastShapes",
                    "callVirtual(Ljava/lang/String;)I",
                    std::slice::from_ref(&hello)
                )
                .await?
                .as_i32()?,
                10
            );
            let sign_arg = if iter % 2 == 0 { iter + 1 } else { -(iter + 1) };
            let expected_thunk = if sign_arg > 0 {
                sign_arg + 10
            } else {
                sign_arg + 20
            };
            assert_eq!(
                vm.try_invoke("IndyFastShapes", "callThunk(I)I", &[Value::Int(sign_arg)])
                    .await?
                    .as_i32()?,
                expected_thunk
            );
            assert_eq!(
                vm.try_invoke("IndyFastShapes", "callConstInt()I", &[] as &[Value])
                    .await?
                    .as_i32()?,
                77
            );
            assert_eq!(
                vm.try_invoke(
                    "IndyFastShapes",
                    "callConstStr()Ljava/lang/String;",
                    &[] as &[Value]
                )
                .await?
                .as_string()?,
                "indy_const"
            );
            assert_eq!(
                vm.try_invoke("IndyFastShapes", "callMutable(I)I", &[Value::Int(iter)])
                    .await?
                    .as_i32()?,
                iter + 1
            );
            assert_eq!(
                vm.try_invoke("IndyFastShapes", "callVolatile(I)I", &[Value::Int(iter)])
                    .await?
                    .as_i32()?,
                iter + 1
            );
            assert_eq!(
                vm.try_invoke("IndyFastShapes", "callCustom(I)I", &[Value::Int(iter)])
                    .await?
                    .as_i32()?,
                iter + 1
            );
            assert_eq!(
                vm.try_invoke("IndyFastShapes", "callCondyInt()I", &[] as &[Value])
                    .await?
                    .as_i32()?,
                314
            );
            assert_eq!(
                vm.try_invoke(
                    "IndyFastShapes",
                    "callCondyStr()Ljava/lang/String;",
                    &[] as &[Value]
                )
                .await?
                .as_string()?,
                "condy_ok"
            );
        }

        // Null receiver on DIRECT_RECEIVER_FAST virtual indy throws NPE.
        assert!(
            vm.try_invoke(
                "IndyFastShapes",
                "callVirtual(Ljava/lang/String;)I",
                &[Value::Object(None)]
            )
            .await
            .is_err()
        );

        // Swap MutableCallSite, VolatileCallSite, and CustomCs targets mid-run and re-invoke!
        let _ = vm
            .invoke("IndyBsmHost", "swapTargets()V", &[] as &[Value])
            .await?;
        for iter in 0..20i32 {
            assert_eq!(
                vm.try_invoke("IndyFastShapes", "callMutable(I)I", &[Value::Int(iter)])
                    .await?
                    .as_i32()?,
                iter + 10
            );
            assert_eq!(
                vm.try_invoke("IndyFastShapes", "callVolatile(I)I", &[Value::Int(iter)])
                    .await?
                    .as_i32()?,
                iter + 20
            );
            assert_eq!(
                vm.try_invoke("IndyFastShapes", "callCustom(I)I", &[Value::Int(iter)])
                    .await?
                    .as_i32()?,
                iter + 10
            );
        }
        Ok(())
    })
}

const JAVA_SPRINT_HOST: &str = r#"
import java.lang.invoke.*;
import java.lang.reflect.*;

public class SprintHost {
    public static class IndyBox {
        public final int value;
        public IndyBox(int value) { this.value = value; }
    }

    public static class IndyBoxCs {
        public final int len;
        public IndyBoxCs(CharSequence cs) { this.len = cs.length(); }
    }

    public static class LazyInitTarget {
        public static int SEED = 0;
        static {
            SEED = 17;
        }
        public static int compute(int x) { return x + SEED; }
    }

    public static class FieldBox {
        public int val = 5;
        public static int sval = 9;
    }

    public static final FieldBox SHARED_BOX = new FieldBox();

    public interface Iface1 { int deepOp(int x); }
    public interface Iface2 extends Iface1 {}
    public interface Iface3 extends Iface2 {}
    public static class Iface3Impl implements Iface3 {
        @Override public int deepOp(int x) { return x + 77; }
    }

    public static int add1(int x) { return x + 1; }
    public static int mul2(int x) { return x * 2; }
    public static int addTwo(int a, int b) { return a + b; }
    public static boolean isPos(int x) { return x > 0; }
    public static int swDef(int sel, int x) { return x - 1; }
    public static int sw0(int sel, int x) { return x + 10; }
    public static int sw1(int sel, int x) { return x + 20; }
    public static int sw2(int sel, int x) { return x + 30; }
    public static int strLenPlus(String s, int x) { return s.length() + x; }

    public static CallSite bsmCtorInt(MethodHandles.Lookup l, String n, MethodType t) throws Throwable {
        return new ConstantCallSite(
            l.findConstructor(IndyBox.class, MethodType.methodType(void.class, int.class)));
    }
    public static CallSite bsmCtorCs(MethodHandles.Lookup l, String n, MethodType t) throws Throwable {
        MethodHandle ctor = l.findConstructor(
            IndyBoxCs.class, MethodType.methodType(void.class, CharSequence.class));
        return new ConstantCallSite(ctor.asType(t));
    }
    public static CallSite bsmSyncIntr(MethodHandles.Lookup l, String n, MethodType t) throws Throwable {
        return new ConstantCallSite(
            l.findStatic(Float.class, "floatToRawIntBits", MethodType.methodType(int.class, float.class)));
    }
    public static CallSite bsmTableSwitch(MethodHandles.Lookup l, String n, MethodType t) throws Throwable {
        MethodType mt = MethodType.methodType(int.class, int.class, int.class);
        MethodHandle sw = MethodHandles.tableSwitch(
            l.findStatic(SprintHost.class, "swDef", mt),
            l.findStatic(SprintHost.class, "sw0", mt),
            l.findStatic(SprintHost.class, "sw1", mt),
            l.findStatic(SprintHost.class, "sw2", mt)
        );
        return new ConstantCallSite(sw);
    }
    public static CallSite bsmTableSwitchConst(MethodHandles.Lookup l, String n, MethodType t) throws Throwable {
        MethodType mt = MethodType.methodType(int.class, int.class, int.class);
        MethodHandle sw = MethodHandles.tableSwitch(
            l.findStatic(SprintHost.class, "swDef", mt),
            l.findStatic(SprintHost.class, "sw0", mt),
            l.findStatic(SprintHost.class, "sw1", mt),
            l.findStatic(SprintHost.class, "sw2", mt)
        );
        return new ConstantCallSite(MethodHandles.insertArguments(sw, 0, 1));
    }
    public static CallSite bsmZero(MethodHandles.Lookup l, String n, MethodType t) {
        return new ConstantCallSite(MethodHandles.dropArguments(MethodHandles.zero(int.class), 0, int.class));
    }
    public static CallSite bsmIdentity(MethodHandles.Lookup l, String n, MethodType t) throws Throwable {
        MethodHandle id = MethodHandles.identity(int.class);
        MethodHandle mul = l.findStatic(SprintHost.class, "mul2", MethodType.methodType(int.class, int.class));
        return new ConstantCallSite(MethodHandles.filterReturnValue(id, mul));
    }
    public static CallSite bsmBoundConst(MethodHandles.Lookup l, String n, MethodType t) throws Throwable {
        MethodHandle mh = l.findStatic(
            SprintHost.class, "strLenPlus", MethodType.methodType(int.class, String.class, int.class));
        return new ConstantCallSite(MethodHandles.insertArguments(mh, 0, "bound_const_str"));
    }
    public static CallSite bsmBoundGetField(MethodHandles.Lookup l, String n, MethodType t) throws Throwable {
        MethodHandle g = l.findGetter(FieldBox.class, "val", int.class);
        MethodHandle mul = l.findStatic(SprintHost.class, "mul2", MethodType.methodType(int.class, int.class));
        return new ConstantCallSite(MethodHandles.filterReturnValue(MethodHandles.insertArguments(g, 0, SHARED_BOX), mul));
    }
    public static CallSite bsmBoundSetField(MethodHandles.Lookup l, String n, MethodType t) throws Throwable {
        MethodHandle s = l.findSetter(FieldBox.class, "val", int.class);
        return new ConstantCallSite(MethodHandles.insertArguments(s, 0, SHARED_BOX));
    }
    public static CallSite bsmBoundGetStatic(MethodHandles.Lookup l, String n, MethodType t) throws Throwable {
        MethodHandle g = l.findStaticGetter(FieldBox.class, "sval", int.class);
        MethodHandle add = l.findStatic(SprintHost.class, "add1", MethodType.methodType(int.class, int.class));
        return new ConstantCallSite(MethodHandles.filterReturnValue(g, add));
    }
    public static CallSite bsmBoundSetStatic(MethodHandles.Lookup l, String n, MethodType t) throws Throwable {
        MethodHandle s = l.findStaticSetter(FieldBox.class, "sval", int.class);
        MethodHandle add = l.findStatic(SprintHost.class, "add1", MethodType.methodType(int.class, int.class));
        return new ConstantCallSite(MethodHandles.filterArguments(s, 0, add));
    }
    public static CallSite bsmLazyStatic(MethodHandles.Lookup l, String n, MethodType t) throws Throwable {
        MethodHandle m = l.findStatic(LazyInitTarget.class, "compute", t);
        MethodHandle add = l.findStatic(SprintHost.class, "add1", t);
        return new ConstantCallSite(MethodHandles.filterReturnValue(m, add));
    }
    public static CallSite bsmGuardCast(MethodHandles.Lookup l, String n, MethodType t) throws Throwable {
        MethodHandle test = l.findStatic(SprintHost.class, "isPos", MethodType.methodType(boolean.class, int.class));
        MethodHandle tMh = l.findStatic(SprintHost.class, "add1", MethodType.methodType(int.class, int.class));
        MethodHandle fMh = l.findStatic(SprintHost.class, "mul2", MethodType.methodType(int.class, int.class));
        return new ConstantCallSite(MethodHandles.guardWithTest(test, tMh, fMh));
    }

    public static boolean condyBool(MethodHandles.Lookup l, String n, Class<?> t) { return true; }
    public static byte condyByte(MethodHandles.Lookup l, String n, Class<?> t) { return (byte) 12; }
    public static char condyChar(MethodHandles.Lookup l, String n, Class<?> t) { return 'K'; }
    public static short condyShort(MethodHandles.Lookup l, String n, Class<?> t) { return (short) 34; }
    public static long condyLong(MethodHandles.Lookup l, String n, Class<?> t) { return 123456L; }
    public static float condyFloat(MethodHandles.Lookup l, String n, Class<?> t) { return 2.5f; }
    public static double condyDouble(MethodHandles.Lookup l, String n, Class<?> t) { return 4.5; }
    public static int condyCircular(MethodHandles.Lookup l, String n, Class<?> t) throws Throwable {
        return (int) Class.forName("SprintIndy").getMethod("callCondyCircular").invoke(null);
    }

    // Same-site checkcast & aastore failing AFTER TypeCheckIc is populated!
    public static int castNumSameSite(Object o) { return ((Number) o).intValue(); }
    public static int castCompSameSite(Object o) { return ((Comparable<?>) o).hashCode(); }
    public static void aastoreSameSite(Object[] arr, int idx, Object val) { arr[idx] = val; }

    // Pre-allocated exception thrown directly out of OSR-compiled loop (hits raw pending_exception!)
    public static long osrThrowPreallocated(int n, RuntimeException ex) {
        long s = 0;
        for (int i = 0; i < n; i++) {
            s += (i & 3);
            if (i == n - 1) {
                throw ex;
            }
        }
        return s;
    }

    // 10 small cold helpers invoked inside hot JIT loop to hit eager slow-call compilation.
    public static int c0(int x) { return x + 1; }
    public static int c1(int x) { return x + 2; }
    public static int c2(int x) { return x + 3; }
    public static int c3(int x) { return x + 4; }
    public static int c4(int x) { return x + 5; }

    public static int runSlowCallEager(int iters) {
        int s = 0;
        for (int i = 0; i < iters; i++) {
            int k = i % 5;
            if (k == 0) s += c0(i);
            else if (k == 1) s += c1(i);
            else if (k == 2) s += c2(i);
            else if (k == 3) s += c3(i);
            else s += c4(i);
        }
        return s;
    }

    private static Method recurseMethod;
    public static int reflectRecurse(int depth) throws Throwable {
        return (int) recurseMethod.invoke(null, depth + 1);
    }

    public static int runSprintSuite() throws Throwable {
        int acc = 0;
        // 1. Drive all synthetic indy & condy call sites past Fast-JIT Tier-1 + TLAB refill!
        Class<?> indy = Class.forName("SprintIndy");
        Method driveAll = indy.getMethod("driveAll", int.class);
        acc += (int) driveAll.invoke(null, 600);

        // Circular condy -> StackOverflowError (or InvocationTargetException wrapping it)
        try {
            indy.getMethod("callCondyCircular").invoke(null);
        } catch (Throwable t) {
            acc += 10;
        }

        // 2. Same-site checkcast failing AFTER TypeCheckIc is warm + same-site aastore OOB!
        Object[] castInputs = new Object[] { Integer.valueOf(7), new Object() };
        String[] strArr = new String[2];
        for (int i = 0; i < 450; i++) {
            Object in = (i < 400) ? castInputs[0] : castInputs[1];
            try { acc += castNumSameSite(in) & 3; } catch (ClassCastException e) { acc += 1; }
            try { acc += castCompSameSite(in) & 3; } catch (ClassCastException e) { acc += 1; }
            try {
                if (i < 400) aastoreSameSite(strArr, i & 1, "ok");
                else if (i < 425) aastoreSameSite(strArr, 5, "bad");
                else aastoreSameSite(strArr, 0, Integer.valueOf(3));
            } catch (ArrayIndexOutOfBoundsException | ArrayStoreException e) {
                acc += 1;
            }
        }

        // 3. OSR loop throwing pre-allocated exception directly via raw athrow!
        RuntimeException pre = new RuntimeException("pre-alloc-osr");
        try {
            osrThrowPreallocated(200_000, pre);
        } catch (RuntimeException e) {
            if (e == pre) acc += 100;
        }

        // 4. Deep interface hierarchy MethodHandle resolution + access failure
        MethodHandles.Lookup l = MethodHandles.lookup();
        MethodHandle deepMh = l.findVirtual(
            Iface3.class, "deepOp", MethodType.methodType(int.class, int.class));
        Iface3 impl = new Iface3Impl();
        for (int i = 0; i < 400; i++) {
            acc += (int) deepMh.invokeExact(impl, i) & 7;
        }
        try {
            MethodHandles.publicLookup().findVirtual(
                String.class, "isLatin1", MethodType.methodType(boolean.class));
        } catch (IllegalAccessException | NoSuchMethodException e) {
            acc += 10;
        }

        // 5. Slow-call eager compilation in Fast-JIT
        acc += runSlowCallEager(1500) & 0xFF;

        // 6. Virtual Thread Object.wait() wake while monitor is HELD + VT interrupted while waiting!
        final Object lock1 = new Object();
        final boolean[] ready1 = new boolean[] { false };
        final boolean[] done1 = new boolean[] { false };
        Thread vt1 = Thread.ofVirtual().start(() -> {
            synchronized (lock1) {
                ready1[0] = true;
                try {
                    lock1.wait();
                } catch (InterruptedException ignored) {}
                done1[0] = true;
            }
        });
        while (!ready1[0]) {
            Thread.sleep(2);
        }
        synchronized (lock1) {
            lock1.notify();
            // Keep lock1 held so vt1 fails try_acquire_with_count on wake and parks as entry waiter!
            Thread.sleep(35);
        }
        vt1.join();
        if (done1[0]) acc += 50;

        final Object lock2 = new Object();
        final boolean[] ready2 = new boolean[] { false };
        final boolean[] int2 = new boolean[] { false };
        Thread vt2 = Thread.ofVirtual().start(() -> {
            synchronized (lock2) {
                ready2[0] = true;
                try {
                    lock2.wait();
                } catch (InterruptedException e) {
                    int2[0] = true;
                }
            }
        });
        while (!ready2[0]) {
            Thread.sleep(2);
        }
        synchronized (lock2) {
            vt2.interrupt();
            Thread.sleep(20);
        }
        vt2.join();
        if (int2[0]) acc += 50;

        // 7. Deep reflective recursion hitting native reentry StackOverflowError!
        recurseMethod = SprintHost.class.getMethod("reflectRecurse", int.class);
        try {
            reflectRecurse(0);
        } catch (Throwable t) {
            acc += 25;
        }
        return acc;
    }
}
"#;

#[expect(
    clippy::too_many_lines,
    clippy::similar_names,
    reason = "builds synthetic Java 11 class with hot indy/condy loops covering Fast-JIT MH compilation"
)]
fn build_sprint_indy_class() -> Result<Vec<u8>> {
    use ristretto_classfile::attributes::{Attribute, BootstrapMethod, Instruction};
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, ConstantPool, JAVA_11, Method, MethodAccessFlags,
        ReferenceKind,
    };

    let mut cp = ConstantPool::new();
    let this_cls = cp.add_class("SprintIndy")?;
    let super_cls = cp.add_class("java/lang/Object")?;
    let host_cls = cp.add_class("SprintHost")?;
    let box_cls = cp.add_class("SprintHost$IndyBox")?;
    let box_cs_cls = cp.add_class("SprintHost$IndyBoxCs")?;
    let code_name = cp.add_utf8("Code")?;
    let bsm_attr_name = cp.add_utf8("BootstrapMethods")?;
    let cs_desc = "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;";

    let mut bsms = Vec::new();
    let mut add_bsm = |name: &str, desc: &str| -> Result<u16> {
        let mref = cp.add_method_ref(host_cls, name, desc)?;
        let mh = cp.add_method_handle(ReferenceKind::InvokeStatic, mref)?;
        let idx = u16::try_from(bsms.len())?;
        bsms.push(BootstrapMethod {
            bootstrap_method_ref: mh,
            arguments: Vec::new(),
        });
        Ok(idx)
    };

    let b_ctor_i = add_bsm("bsmCtorInt", cs_desc)?;
    let b_ctor_cs = add_bsm("bsmCtorCs", cs_desc)?;
    let b_intr = add_bsm("bsmSyncIntr", cs_desc)?;
    let b_tsw = add_bsm("bsmTableSwitch", cs_desc)?;
    let b_tsw_c = add_bsm("bsmTableSwitchConst", cs_desc)?;
    let b_zero = add_bsm("bsmZero", cs_desc)?;
    let b_id = add_bsm("bsmIdentity", cs_desc)?;
    let b_const = add_bsm("bsmBoundConst", cs_desc)?;
    let b_gf = add_bsm("bsmBoundGetField", cs_desc)?;
    let b_sf = add_bsm("bsmBoundSetField", cs_desc)?;
    let b_gs = add_bsm("bsmBoundGetStatic", cs_desc)?;
    let b_ss = add_bsm("bsmBoundSetStatic", cs_desc)?;
    let b_lazy = add_bsm("bsmLazyStatic", cs_desc)?;
    let b_guard = add_bsm("bsmGuardCast", cs_desc)?;

    let b_cz = add_bsm(
        "condyBool",
        "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/Class;)Z",
    )?;
    let b_cb = add_bsm(
        "condyByte",
        "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/Class;)B",
    )?;
    let b_cc = add_bsm(
        "condyChar",
        "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/Class;)C",
    )?;
    let b_cs = add_bsm(
        "condyShort",
        "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/Class;)S",
    )?;
    let b_cj = add_bsm(
        "condyLong",
        "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/Class;)J",
    )?;
    let b_cf = add_bsm(
        "condyFloat",
        "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/Class;)F",
    )?;
    let b_cd = add_bsm(
        "condyDouble",
        "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/Class;)D",
    )?;
    let b_ccirc = add_bsm(
        "condyCircular",
        "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/Class;)I",
    )?;

    let i_ctor_i = cp.add_invoke_dynamic(b_ctor_i, "ci", "(I)LSprintHost$IndyBox;")?;
    let i_ctor_cs = cp.add_invoke_dynamic(
        b_ctor_cs,
        "ccs",
        "(Ljava/lang/String;)LSprintHost$IndyBoxCs;",
    )?;
    let i_intr = cp.add_invoke_dynamic(b_intr, "fi", "(F)I")?;
    let i_tsw = cp.add_invoke_dynamic(b_tsw, "ts", "(II)I")?;
    let i_tsw_c = cp.add_invoke_dynamic(b_tsw_c, "tsc", "(I)I")?;
    let i_zero = cp.add_invoke_dynamic(b_zero, "zr", "(I)I")?;
    let i_id = cp.add_invoke_dynamic(b_id, "id", "(I)I")?;
    let i_const = cp.add_invoke_dynamic(b_const, "bc", "(I)I")?;
    let i_gf = cp.add_invoke_dynamic(b_gf, "gf", "()I")?;
    let i_sf = cp.add_invoke_dynamic(b_sf, "sf", "(I)V")?;
    let i_gs = cp.add_invoke_dynamic(b_gs, "gs", "()I")?;
    let i_ss = cp.add_invoke_dynamic(b_ss, "ss", "(I)V")?;
    let i_lazy = cp.add_invoke_dynamic(b_lazy, "lz", "(I)I")?;
    let i_guard = cp.add_invoke_dynamic(b_guard, "gd", "(I)I")?;

    let d_z = cp.add_dynamic(b_cz, "dz", "Z")?;
    let d_b = cp.add_dynamic(b_cb, "db", "B")?;
    let d_c = cp.add_dynamic(b_cc, "dc", "C")?;
    let d_s = cp.add_dynamic(b_cs, "ds", "S")?;
    let d_j = cp.add_dynamic(b_cj, "dj", "J")?;
    let d_f = cp.add_dynamic(b_cf, "df", "F")?;
    let d_d = cp.add_dynamic(b_cd, "dd", "D")?;
    let d_circ = cp.add_dynamic(b_ccirc, "dcirc", "I")?;

    let f_box_val = cp.add_field_ref(box_cls, "value", "I")?;
    let f_boxcs_len = cp.add_field_ref(box_cs_cls, "len", "I")?;
    let str_hello = cp.add_string("hello_indy")?;
    let m_step = cp.add_method_ref(this_cls, "step", "(I)I")?;

    let mut mk = |name: &str,
                  desc: &str,
                  max_s: u16,
                  max_l: u16,
                  code: Vec<Instruction>|
     -> Result<Method> {
        Ok(Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: cp.add_utf8(name)?,
            descriptor_index: cp.add_utf8(desc)?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: max_s,
                max_locals: max_l,
                code,
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        })
    };

    // `step(int i)` exercises EVERY single indy & condy site once; called 600 times by `driveAll`.
    let step_code = vec![
        // acc (local 1) = 0
        Instruction::Iconst_0,
        Instruction::Istore_1,
        // acc += indyCtorInt(i).value
        Instruction::Iload_1,
        Instruction::Iload_0,
        Instruction::Invokedynamic(i_ctor_i),
        Instruction::Getfield(f_box_val),
        Instruction::Iadd,
        Instruction::Istore_1,
        // acc += indyCtorCs("hello_indy").len
        Instruction::Iload_1,
        Instruction::Ldc_w(str_hello),
        Instruction::Invokedynamic(i_ctor_cs),
        Instruction::Getfield(f_boxcs_len),
        Instruction::Iadd,
        Instruction::Istore_1,
        // acc += indySyncIntr((float) i) & 7
        Instruction::Iload_1,
        Instruction::Iload_0,
        Instruction::I2f,
        Instruction::Invokedynamic(i_intr),
        Instruction::Bipush(7),
        Instruction::Iand,
        Instruction::Iadd,
        Instruction::Istore_1,
        // acc += indyTableSwitch((i & 3) - 1, i)
        Instruction::Iload_1,
        Instruction::Iload_0,
        Instruction::Iconst_3,
        Instruction::Iand,
        Instruction::Iconst_1,
        Instruction::Isub,
        Instruction::Iload_0,
        Instruction::Invokedynamic(i_tsw),
        Instruction::Iadd,
        Instruction::Istore_1,
        // acc += indyTableSwitchConst(i)
        Instruction::Iload_1,
        Instruction::Iload_0,
        Instruction::Invokedynamic(i_tsw_c),
        Instruction::Iadd,
        Instruction::Istore_1,
        // acc += indyZero(i) + indyIdentity(i) + indyBoundConst(i)
        Instruction::Iload_1,
        Instruction::Iload_0,
        Instruction::Invokedynamic(i_zero),
        Instruction::Iadd,
        Instruction::Iload_0,
        Instruction::Invokedynamic(i_id),
        Instruction::Iadd,
        Instruction::Iload_0,
        Instruction::Invokedynamic(i_const),
        Instruction::Iadd,
        Instruction::Istore_1,
        // indyBoundSetField(i); acc += indyBoundGetField();
        Instruction::Iload_0,
        Instruction::Invokedynamic(i_sf),
        Instruction::Iload_1,
        Instruction::Invokedynamic(i_gf),
        Instruction::Iadd,
        Instruction::Istore_1,
        // indyBoundSetStatic(i); acc += indyBoundGetStatic();
        Instruction::Iload_0,
        Instruction::Invokedynamic(i_ss),
        Instruction::Iload_1,
        Instruction::Invokedynamic(i_gs),
        Instruction::Iadd,
        Instruction::Istore_1,
        // acc += indyLazyStatic(i) + indyGuardCast((i & 1) == 0 ? 5 : -5)
        Instruction::Iload_1,
        Instruction::Iload_0,
        Instruction::Invokedynamic(i_lazy),
        Instruction::Iadd,
        Instruction::Iload_0,
        Instruction::Iconst_1,
        Instruction::Iand,
        Instruction::Bipush(5),
        Instruction::Isub,
        Instruction::Invokedynamic(i_guard),
        Instruction::Iadd,
        Instruction::Istore_1,
        // All 7 primitive condy types!
        Instruction::Iload_1,
        Instruction::Ldc_w(d_z),
        Instruction::Iadd,
        Instruction::Ldc_w(d_b),
        Instruction::Iadd,
        Instruction::Ldc_w(d_c),
        Instruction::Iadd,
        Instruction::Ldc_w(d_s),
        Instruction::Iadd,
        Instruction::Ldc2_w(d_j),
        Instruction::L2i,
        Instruction::Iadd,
        Instruction::Ldc_w(d_f),
        Instruction::F2i,
        Instruction::Iadd,
        Instruction::Ldc2_w(d_d),
        Instruction::D2i,
        Instruction::Iadd,
        Instruction::Ireturn,
    ];

    // `driveAll(int n)`: for (int i = 0; i < n; i++) sum += step(i); return sum;
    // Byte offsets:
    // 0: Iconst_0 (1)
    // 1: Istore_1 (1) -> sum
    // 2: Iconst_0 (1)
    // 3: Istore_2 (1) -> i
    // 4: Iload_2 (1)
    // 5: Iload_0 (1)
    // 6: If_icmpge(+15 -> 21) (3)
    // 9: Iload_1 (1)
    // 10: Iload_2 (1)
    // 11: Invokestatic(m_step) (3)
    // 14: Iadd (1)
    // 15: Istore_1 (1)
    // 16: Iinc(2, 1) (3)
    // 19: Goto(-15 -> 4) (3) -> wait 19-15=4!
    // 22: Iload_1 (1) -> wait: 19+3 = 22! So If_icmpge at 6 needs +16 -> 22!
    let drive_code = vec![
        Instruction::Iconst_0,
        Instruction::Istore_1,
        Instruction::Iconst_0,
        Instruction::Istore_2,
        Instruction::Iload_2,
        Instruction::Iload_0,
        Instruction::If_icmpge(16),
        Instruction::Iload_1,
        Instruction::Iload_2,
        Instruction::Invokestatic(m_step),
        Instruction::Iadd,
        Instruction::Istore_1,
        Instruction::Iinc(2, 1),
        Instruction::Goto(-15),
        Instruction::Iload_1,
        Instruction::Ireturn,
    ];

    let methods = vec![
        mk("step", "(I)I", 8, 4, step_code)?,
        mk("driveAll", "(I)I", 6, 4, drive_code)?,
        mk(
            "callCondyCircular",
            "()I",
            4,
            2,
            vec![Instruction::Ldc_w(d_circ), Instruction::Ireturn],
        )?,
    ];

    let cf = ClassFile {
        version: JAVA_11,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        this_class: this_cls,
        super_class: super_cls,
        methods,
        attributes: vec![Attribute::BootstrapMethods {
            name_index: bsm_attr_name,
            methods: bsms,
        }],
        ..Default::default()
    };
    let mut bytes = Vec::new();
    cf.to_bytes(&mut bytes)?;
    Ok(bytes)
}

#[test]
fn sprint_fast_jit_indy_mh_fields_osr_and_vt_wait_coverage() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let src_dir = tmp.path().join("src");
    let cls_dir = tmp.path().join("classes");
    fs::create_dir_all(&src_dir)?;
    fs::create_dir_all(&cls_dir)?;
    let host_java = src_dir.join("SprintHost.java");
    fs::write(&host_java, JAVA_SPRINT_HOST)?;
    let home = common::java::home(JAVA_25_VERSION)?;
    let out = common::java::compile_sources(
        &home,
        &src_dir,
        &cls_dir,
        &[host_java],
        &[],
        None,
        false,
        Duration::from_secs(60),
    )?;
    assert!(
        out.success(),
        "javac SprintHost failed:\nstdout: {}\nstderr: {}",
        out.stdout,
        out.stderr
    );
    fs::write(cls_dir.join("SprintIndy.class"), build_sprint_indy_class()?)?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let gc = GarbageCollector::with_config(
            Configuration::builder()
                .max_heap_bytes(128 * 1024 * 1024)
                .threads(2)
                .build(),
        );
        let config = ConfigurationBuilder::new()
            .garbage_collector(gc)
            .java_version(JAVA_25_VERSION)
            .class_path(ClassPath::from(std::slice::from_ref(&cls_dir)))
            .verify_mode(VerifyMode::None)
            .batch_compilation(true)
            .build()?;
        let vm = VM::new(config).await?;
        let res = vm
            .try_invoke("SprintHost", "runSprintSuite()I", &[] as &[Value])
            .await?
            .as_i32()?;
        assert!(res > 0, "unexpected sprint suite result: {res}");
        Ok(())
    })
}

fn build_reg_switch_back_class() -> Result<Vec<u8>> {
    use ristretto_classfile::attributes::{Attribute, Instruction, LookupSwitch, TableSwitch};
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, ConstantPool, JAVA_11, Method, MethodAccessFlags,
    };

    let mut cp = ConstantPool::new();
    let this_cls = cp.add_class("RegSwitchBack")?;
    let super_cls = cp.add_class("java/lang/Object")?;
    let code_name = cp.add_utf8("Code")?;

    // Byte 0: Iinc(0, -1) [3B], Byte 3: Iload_0 [1B], Byte 4: Tableswitch/Lookupswitch [20B], Byte 24: Iload_0 [1B], Byte 25: Ireturn [1B].
    let ts_code = vec![
        Instruction::Iinc(0, -1),
        Instruction::Iload_0,
        Instruction::Tableswitch(Box::new(TableSwitch {
            default: -4,
            low: 0,
            high: 0,
            offsets: vec![20],
        })),
        Instruction::Iload_0,
        Instruction::Ireturn,
    ];
    let ls_code = vec![
        Instruction::Iinc(0, -1),
        Instruction::Iload_0,
        Instruction::Lookupswitch(Box::new(LookupSwitch {
            default: -4,
            pairs: std::iter::once((0, 20)).collect(),
        })),
        Instruction::Iload_0,
        Instruction::Ireturn,
    ];

    let mut mk = |name: &str, code: Vec<Instruction>| -> Result<Method> {
        Ok(Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: cp.add_utf8(name)?,
            descriptor_index: cp.add_utf8("(I)I")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 2,
                max_locals: 2,
                code,
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        })
    };

    let methods = vec![mk("tsBack", ts_code)?, mk("lsBack", ls_code)?];
    let cf = ClassFile {
        version: JAVA_11,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        this_class: this_cls,
        super_class: super_cls,
        methods,
        ..Default::default()
    };
    let mut bytes = Vec::new();
    cf.to_bytes(&mut bytes)?;
    Ok(bytes)
}

fn build_missing_super_class_bytes() -> Result<Vec<u8>> {
    use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, JAVA_11};

    let mut cp = ConstantPool::new();
    let this_cls = cp.add_class("DerivedMissingSuper")?;
    let super_cls = cp.add_class("NonExistentSuperForCov")?;
    let cf = ClassFile {
        version: JAVA_11,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        this_class: this_cls,
        super_class: super_cls,
        ..Default::default()
    };
    let mut bytes = Vec::new();
    cf.to_bytes(&mut bytes)?;
    Ok(bytes)
}

const JAVA_SPRINT_AGENT: &str = r#"
import java.lang.instrument.*;
import java.security.ProtectionDomain;

public class SprintAgent {
    public static int events = 0;
    public static Instrumentation INST;

    public static void premain(String args, Instrumentation inst) throws Throwable {
        INST = inst;
        if (inst.isRetransformClassesSupported()) events++;
        if (inst.isRedefineClassesSupported()) events++;
        ClassFileTransformer tr = new ClassFileTransformer() {
            @Override
            public byte[] transform(
                ClassLoader loader,
                String className,
                Class<?> classBeingRedefined,
                ProtectionDomain protectionDomain,
                byte[] classfileBuffer
            ) {
                events++;
                if ("java/util/BitSet".equals(className)) {
                    return classfileBuffer.clone();
                }
                return null;
            }
        };
        inst.addTransformer(tr, true);
        // Load an unloaded bootstrap class while transformer is active -> hits find_bootstrap_class transform path!
        Class<?> bs = Class.forName("java.util.BitSet");
        if (inst.isModifiableClass(bs)) {
            inst.retransformClasses(bs);
        }
        if (inst.getObjectSize(new Object()) > 0) events++;
        if (inst.getAllLoadedClasses().length > 0) events++;
        if (inst.getInitiatedClasses(null).length > 0) events++;
        inst.removeTransformer(tr);
    }
}
"#;

const JAVA_STDLIB_COV_SUITE: &str = r#"
import java.awt.*;
import java.awt.geom.GeneralPath;
import java.awt.image.BufferedImage;
import java.io.*;
import java.net.*;
import java.nio.ByteBuffer;
import java.nio.channels.*;
import java.util.Iterator;
import java.util.zip.*;
import javax.imageio.*;
import javax.imageio.plugins.jpeg.*;
import javax.imageio.stream.*;

public class StdlibCovSuite {
    public static class MissingSuperLoader extends ClassLoader {
        public Class<?> defineRaw(String name, byte[] b) {
            return defineClass(name, b, 0, b.length);
        }
        @Override
        protected Class<?> loadClass(String name, boolean resolve) throws ClassNotFoundException {
            if ("NonExistentSuperForCov".equals(name)) {
                throw new ClassNotFoundException("synthetic missing super");
            }
            return super.loadClass(name, resolve);
        }
    }

    public static int runClassLoaderDerivationError(byte[] badDerived) {
        MissingSuperLoader loader = new MissingSuperLoader();
        try {
            loader.defineRaw("DerivedMissingSuper", badDerived);
            return 0;
        } catch (NoClassDefFoundError e) {
            return (e.getCause() instanceof ClassNotFoundException) ? 10 : 5;
        }
    }

    public static int runNioSocketsAndClassicSockets() throws Throwable {
        int acc = 0;
        // 1. Non-blocking SocketChannel connect + finishConnect + write0/writev0 WouldBlock + read0 WouldBlock
        try (ServerSocketChannel ssc = ServerSocketChannel.open()) {
            ssc.bind(new InetSocketAddress("127.0.0.1", 0));
            InetSocketAddress addr = (InetSocketAddress) ssc.getLocalAddress();

            try (SocketChannel client = SocketChannel.open()) {
                client.configureBlocking(false);
                client.setOption(StandardSocketOptions.SO_SNDBUF, 4096);
                client.connect(addr);
                try (SocketChannel server = ssc.accept()) {
                    server.configureBlocking(false);
                    server.setOption(StandardSocketOptions.SO_RCVBUF, 4096);
                    long deadline = System.currentTimeMillis() + 2000;
                    while (!client.finishConnect() && System.currentTimeMillis() < deadline) {
                        Thread.sleep(1);
                    }
                    acc += client.isConnected() ? 10 : 0;

                    // Non-blocking read when empty -> WouldBlock -> returns 0
                    ByteBuffer rbuf = ByteBuffer.allocate(64);
                    if (server.read(rbuf) == 0) acc += 5;

                    // Fill kernel send buffer until non-blocking write returns 0 (WouldBlock)
                    ByteBuffer chunk = ByteBuffer.allocate(16384);
                    for (int i = 0; i < 1024; i++) {
                        chunk.clear();
                        int n = client.write(chunk);
                        if (n == 0) {
                            acc += 10;
                            break;
                        }
                    }
                    // Gathering writev while send buffer is full -> WouldBlock!
                    ByteBuffer[] vec = new ByteBuffer[] {
                        ByteBuffer.allocate(8192), ByteBuffer.allocate(8192)
                    };
                    for (int i = 0; i < 64; i++) {
                        vec[0].clear();
                        vec[1].clear();
                        long n = client.write(vec);
                        if (n == 0) {
                            acc += 10;
                            break;
                        }
                    }

                    // Switch client to BLOCKING with a full send buffer; spawn drainer thread so
                    // blocking write0 AND writev0 hit WouldBlock -> stream.writable()!
                    client.configureBlocking(true);
                    server.configureBlocking(true);
                    Thread drainer = new Thread(() -> {
                        try {
                            Thread.sleep(20);
                            ByteBuffer drain = ByteBuffer.allocate(65536);
                            long end = System.currentTimeMillis() + 1000;
                            while (System.currentTimeMillis() < end) {
                                drain.clear();
                                int r = server.read(drain);
                                if (r <= 0) break;
                            }
                        } catch (Throwable ignored) {}
                    });
                    drainer.start();
                    chunk.clear();
                    if (client.write(chunk) > 0) acc += 10;
                    vec[0].clear();
                    vec[1].clear();
                    if (client.write(vec) > 0) acc += 10;
                    client.shutdownOutput();
                    drainer.join(2000);
                }
            }
        }

        // 2. Classic java.net.Socket connect with timeout + SO_TIMEOUT + DatagramSocket loopback
        try (ServerSocket ss = new ServerSocket(0, 4, InetAddress.getByName("127.0.0.1"))) {
            int port = ss.getLocalPort();
            Thread accThr = new Thread(() -> {
                try (Socket s = ss.accept()) {
                    Thread.sleep(60);
                } catch (Throwable ignored) {}
            });
            accThr.start();
            try (Socket c = new Socket()) {
                c.connect(new InetSocketAddress("127.0.0.1", port), 1000);
                c.setSoTimeout(25);
                try {
                    c.getInputStream().read();
                } catch (SocketTimeoutException e) {
                    acc += 10;
                }
                // Connecting already-connected socket throws SocketException!
                try {
                    c.connect(new InetSocketAddress("127.0.0.1", port), 100);
                } catch (IOException e) {
                    acc += 5;
                }
            }
            accThr.join(1000);
        }

        try (DatagramSocket ds1 = new DatagramSocket(0, InetAddress.getByName("127.0.0.1"));
             DatagramSocket ds2 = new DatagramSocket(0, InetAddress.getByName("127.0.0.1"))) {
            byte[] payload = "ping".getBytes("UTF-8");
            ds1.send(new DatagramPacket(payload, payload.length, InetAddress.getByName("127.0.0.1"), ds2.getLocalPort()));
            ds2.setSoTimeout(500);
            DatagramPacket rx = new DatagramPacket(new byte[16], 16);
            ds2.receive(rx);
            acc += rx.getLength();
        }

        // Loopback reachability check
        try {
            if (InetAddress.getLoopbackAddress().isReachable(30)) acc += 5;
        } catch (Throwable ignored) {}
        return acc;
    }

    public static int runDeflaterJpegAndJava2d() throws Throwable {
        int acc = 0;
        // 1. Deflater + Inflater with preset dictionary, setLevel, setStrategy, SYNC_FLUSH/FULL_FLUSH,
        //    plus ByteBuffer-backed deflate/inflate paths!
        byte[] dict = "common_dictionary_words_for_zlib".getBytes("UTF-8");
        byte[] input = "common_dictionary_words_for_zlib repeated common_dictionary_words_for_zlib!".getBytes("UTF-8");
        byte[] comp = new byte[512];
        Deflater def = new Deflater(Deflater.DEFAULT_COMPRESSION);
        def.setDictionary(dict);
        def.setInput(input, 0, input.length / 2);
        int n1 = def.deflate(comp, 0, comp.length, Deflater.SYNC_FLUSH);
        def.setLevel(Deflater.BEST_SPEED);
        def.setStrategy(Deflater.FILTERED);
        def.setInput(input, input.length / 2, input.length - input.length / 2);
        int n2 = def.deflate(comp, n1, comp.length - n1, Deflater.FULL_FLUSH);
        def.finish();
        int n3 = def.deflate(comp, n1 + n2, comp.length - n1 - n2);
        int totalComp = n1 + n2 + n3;
        def.reset();
        // Heap & Direct ByteBuffer deflate paths
        def.setLevel(Deflater.NO_COMPRESSION);
        def.setStrategy(Deflater.HUFFMAN_ONLY);
        def.setDictionary(ByteBuffer.wrap(dict));
        def.setInput(ByteBuffer.wrap(input));
        ByteBuffer heapOut = ByteBuffer.allocate(512);
        def.finish();
        int hb = def.deflate(heapOut, Deflater.NO_FLUSH);
        def.reset();
        ByteBuffer dirIn = ByteBuffer.allocateDirect(input.length);
        dirIn.put(input).flip();
        ByteBuffer dirOut = ByteBuffer.allocateDirect(512);
        def.setLevel(Deflater.BEST_COMPRESSION);
        def.setStrategy(Deflater.DEFAULT_STRATEGY);
        def.setInput(dirIn);
        def.finish();
        int db = def.deflate(dirOut, Deflater.SYNC_FLUSH);
        def.end();
        acc += (totalComp > 0 && hb >= 0 && db > 0) ? 20 : 0;

        Inflater inf = new Inflater();
        inf.setInput(comp, 0, totalComp);
        byte[] out = new byte[256];
        int dec = inf.inflate(out);
        if (dec == 0 && inf.needsDictionary()) {
            inf.setDictionary(dict);
            dec = inf.inflate(out);
        }
        inf.reset();
        dirOut.flip();
        inf.setInput(dirOut);
        ByteBuffer dirDec = ByteBuffer.allocateDirect(256);
        int ddec = inf.inflate(dirDec);
        inf.end();
        acc += (dec == input.length && ddec == input.length) ? 20 : 0;

        // 2. Java2D BufferedImage across pixel formats + AlphaComposite modes + GeneralPath + drawImage
        int[] imgTypes = new int[] {
            BufferedImage.TYPE_INT_RGB,
            BufferedImage.TYPE_INT_ARGB,
            BufferedImage.TYPE_4BYTE_ABGR,
            BufferedImage.TYPE_3BYTE_BGR,
            BufferedImage.TYPE_BYTE_GRAY,
            BufferedImage.TYPE_USHORT_GRAY
        };
        int[] rules = new int[] {
            AlphaComposite.SRC_OVER,
            AlphaComposite.SRC,
            AlphaComposite.SRC_IN,
            AlphaComposite.SRC_OUT,
            AlphaComposite.DST_OVER,
            AlphaComposite.XOR,
            AlphaComposite.CLEAR
        };
        BufferedImage img = new BufferedImage(32, 32, BufferedImage.TYPE_INT_RGB);
        for (int idx = 0; idx < imgTypes.length; idx++) {
            BufferedImage bi = new BufferedImage(32, 32, imgTypes[idx]);
            Graphics2D g = bi.createGraphics();
            g.setColor(Color.WHITE);
            g.fillRect(0, 0, 32, 32);
            g.setComposite(AlphaComposite.getInstance(rules[idx % rules.length], 0.5f));
            g.setColor(new Color(40, 120, 220, 180));
            GeneralPath path = new GeneralPath();
            path.moveTo(2, 2);
            path.lineTo(28, 4);
            path.quadTo(30, 16, 24, 28);
            path.curveTo(18, 30, 10, 26, 4, 24);
            path.closePath();
            g.fill(path);
            g.setColor(Color.RED);
            g.draw(path);
            g.drawOval(4, 4, 20, 20);
            g.fillArc(6, 6, 16, 16, 15, 240);
            g.rotate(0.25, 16, 16);
            g.drawImage(img, 0, 0, 16, 16, null);
            g.dispose();
            if (idx == 0) img = bi;
            acc += (bi.getWidth() == 32) ? 2 : 0;
        }

        // 3. JPEG ImageWriter sequence (writeTables!) + standard JPEG write/readback + corrupt error path!
        Iterator<ImageWriter> it = ImageIO.getImageWritersByFormatName("jpeg");
        if (it.hasNext()) {
            ImageWriter writer = it.next();
            ByteArrayOutputStream seqBaos = new ByteArrayOutputStream();
            try (ImageOutputStream ios = ImageIO.createImageOutputStream(seqBaos)) {
                writer.setOutput(ios);
                JPEGImageWriteParam param = new JPEGImageWriteParam(null);
                param.setEncodeTables(
                    new JPEGQTable[] { JPEGQTable.K1Div2Luminance, JPEGQTable.K2Div2Chrominance },
                    new JPEGHuffmanTable[] { JPEGHuffmanTable.StdDCLuminance, JPEGHuffmanTable.StdDCChrominance },
                    new JPEGHuffmanTable[] { JPEGHuffmanTable.StdACLuminance, JPEGHuffmanTable.StdACChrominance }
                );
                writer.prepareWriteSequence(null);
                writer.writeToSequence(new IIOImage(img, null, null), param);
                writer.endWriteSequence();
            } finally {
                writer.dispose();
            }
            if (seqBaos.size() > 0) acc += 15;
            // Reading the abbreviated sequence stream without tables triggers JPEG decoder error path cleanly!
            try {
                ImageIO.read(new ByteArrayInputStream(seqBaos.toByteArray()));
            } catch (IOException expected) {
                acc += 5;
            }
            // Standard standalone JPEG write + readback
            ByteArrayOutputStream fullBaos = new ByteArrayOutputStream();
            if (ImageIO.write(img, "jpeg", fullBaos)) {
                BufferedImage decoded = ImageIO.read(new ByteArrayInputStream(fullBaos.toByteArray()));
                if (decoded != null && decoded.getWidth() == 32) acc += 15;
            }
        }

        // 4. System.arraycopy edge cases (overlapping forward/backward, all primitive arrays, errors) + Thread API
        int[] ia = new int[] { 1, 2, 3, 4, 5, 6 };
        System.arraycopy(ia, 0, ia, 2, 4);
        System.arraycopy(ia, 2, ia, 0, 4);
        long[] ja = new long[] { 1L, 2L, 3L, 4L };
        System.arraycopy(ja, 0, ja, 1, 3);
        short[] sa = new short[] { 1, 2, 3, 4 };
        System.arraycopy(sa, 0, sa, 1, 3);
        char[] ca = new char[] { 'a', 'b', 'c', 'd' };
        System.arraycopy(ca, 0, ca, 1, 3);
        float[] fa = new float[] { 1f, 2f, 3f, 4f };
        System.arraycopy(fa, 0, fa, 1, 3);
        double[] da = new double[] { 1.0, 2.0, 3.0, 4.0 };
        System.arraycopy(da, 0, da, 1, 3);
        boolean[] za = new boolean[] { true, false, true, false };
        System.arraycopy(za, 0, za, 1, 3);
        try { System.arraycopy(ia, -1, ia, 0, 1); } catch (IndexOutOfBoundsException e) { acc++; }
        try { System.arraycopy(new Object[] { Integer.valueOf(1) }, 0, new String[1], 0, 1); } catch (ArrayStoreException e) { acc++; }
        try { System.arraycopy(ia, 0, ja, 0, 1); } catch (ArrayStoreException e) { acc++; }
        Thread.yield();
        Thread.onSpinWait();
        if (Thread.getAllStackTraces().size() > 0) acc += 5;
        Object ml = new Object();
        synchronized (ml) {
            if (Thread.holdsLock(ml)) acc += 5;
        }
        Thread helper = new Thread(() -> {
            try { Thread.sleep(10); } catch (InterruptedException ignored) {}
        }, "cov-helper");
        helper.setPriority(Thread.NORM_PRIORITY);
        helper.setDaemon(true);
        helper.start();
        helper.join(500, 100);
        acc += (!helper.isAlive()) ? 5 : 0;
        return acc;
    }
}
"#;

#[expect(
    clippy::too_many_lines,
    reason = "exercises Reg-VM backward switch yields, Java agent instrumentation, ClassLoader derivation errors, NIO sockets, Deflater, JPEG writeTables, and Java2D"
)]
#[test]
fn sprint_reg_vm_switches_java_agent_classloader_nio_and_stdlib_coverage() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let src_dir = tmp.path().join("src");
    let cls_dir = tmp.path().join("classes");
    fs::create_dir_all(&src_dir)?;
    fs::create_dir_all(&cls_dir)?;

    let agent_java = src_dir.join("SprintAgent.java");
    let suite_java = src_dir.join("StdlibCovSuite.java");
    fs::write(&agent_java, JAVA_SPRINT_AGENT)?;
    fs::write(&suite_java, JAVA_STDLIB_COV_SUITE)?;
    let home = common::java::home(JAVA_25_VERSION)?;
    let out = common::java::compile_sources(
        &home,
        &src_dir,
        &cls_dir,
        &[agent_java, suite_java],
        &[],
        None,
        false,
        Duration::from_secs(60),
    )?;
    assert!(
        out.success(),
        "javac SprintAgent/StdlibCovSuite failed:\nstdout: {}\nstderr: {}",
        out.stdout,
        out.stderr
    );

    fs::write(
        cls_dir.join("RegSwitchBack.class"),
        build_reg_switch_back_class()?,
    )?;

    let agent_cls_bytes = fs::read(cls_dir.join("SprintAgent.class"))?;
    let agent_tr_bytes = fs::read(cls_dir.join("SprintAgent$1.class"))?;
    let agent_manifest = b"Manifest-Version: 1.0\r\nPremain-Class: SprintAgent\r\nCan-Retransform-Classes: true\r\nCan-Redefine-Classes: true\r\n\r\n";
    let agent_jar = tmp.path().join("sprint-agent.jar");
    fs::write(
        &agent_jar,
        build_store_jar(&[
            ("META-INF/MANIFEST.MF", agent_manifest),
            ("SprintAgent.class", &agent_cls_bytes),
            ("SprintAgent$1.class", &agent_tr_bytes),
        ]),
    )?;

    let bad_derived_bytes = build_missing_super_class_bytes()?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let config = ConfigurationBuilder::new()
            .java_version(JAVA_25_VERSION)
            .class_path(ClassPath::from(std::slice::from_ref(&cls_dir)))
            .add_java_agent(JavaAgent::new(agent_jar, Some("sprint".to_owned())))
            .verify_mode(VerifyMode::None)
            .interpreted(true)
            .build()?;
        let vm = VM::new(config).await?;

        // 1. Reg-VM backward tableswitch & lookupswitch tick-yields!
        let ts_res = vm
            .try_invoke("RegSwitchBack", "tsBack(I)I", &[Value::Int(100_000)])
            .await;
        assert_eq!(ts_res.expect("tsBack").as_i32()?, 0);
        let ls_res = vm
            .try_invoke("RegSwitchBack", "lsBack(I)I", &[Value::Int(100_000)])
            .await;
        assert_eq!(ls_res.expect("lsBack").as_i32()?, 0);

        // 2. ClassLoader derivation error (CNFE -> NoClassDefFoundError with cause)
        let bad_arr = Value::new_object(
            vm.garbage_collector(),
            Reference::from(
                bad_derived_bytes
                    .into_iter()
                    .map(u8::cast_signed)
                    .collect::<Vec<_>>(),
            ),
        );
        let cl_res = vm
            .try_invoke(
                "StdlibCovSuite",
                "runClassLoaderDerivationError([B)I",
                &[bad_arr],
            )
            .await
            .expect("runClassLoaderDerivationError")
            .as_i32()?;
        assert_eq!(cl_res, 10);

        // 3. NIO non-blocking & blocking SocketChannel WouldBlock + classic sockets
        let sock_res = vm
            .try_invoke(
                "StdlibCovSuite",
                "runNioSocketsAndClassicSockets()I",
                &[] as &[Value],
            )
            .await
            .expect("runNioSocketsAndClassicSockets")
            .as_i32()?;
        assert!(
            sock_res >= 25,
            "unexpected socket coverage result: {sock_res}"
        );

        // 4. Deflater/Inflater + Java2D + JPEG writeTables
        let std_res = vm
            .try_invoke(
                "StdlibCovSuite",
                "runDeflaterJpegAndJava2d()I",
                &[] as &[Value],
            )
            .await
            .expect("runDeflaterJpegAndJava2d")
            .as_i32()?;
        assert!(
            std_res >= 40,
            "unexpected stdlib coverage result: {std_res}"
        );
        Ok(())
    })
}

const JAVA_VH_MH_WAVE: &str = r#"
import java.lang.invoke.*;
import java.nio.ByteOrder;

public class VhMhWaveSuite {
    public static class Holder {
        public int iv = 1;
        public long jv = 2L;
        public float fv = 1.5f;
        public double dv = 2.5;
        public byte bv = 3;
        public short sv = 4;
        public char cv = 'A';
        public boolean zv = true;
        public Object ov = "init";
        public static int siv = 10;
        public static long sjv = 20L;
        public static Object sov = "sinit";
    }

    public static int sum3(int a, int b, int c) { return a + b + c; }
    public static int varSum(int base, int... rest) {
        int s = base;
        for (int r : rest) s += r;
        return s;
    }
    public static int mayThrow(int x) {
        if (x < 0) throw new IllegalArgumentException("neg");
        return x * 2;
    }
    public static int handleErr(IllegalArgumentException e, int x) {
        return -x + 100;
    }
    public static int loopBody(int acc, int idx) { return acc + idx; }
    public static int loopInit() { return 0; }
    public static int loopIter(int n) { return n; }

    public static int callCatch(MethodHandle h, int x) throws Throwable { return (int) h.invokeExact(x); }
    public static int callSpread(MethodHandle h, int[] arr) throws Throwable { return (int) h.invokeExact(arr); }
    public static int callCollect(MethodHandle h, int a, int b, int c) throws Throwable { return (int) h.invokeExact(a, b, c); }
    public static int callCounted(MethodHandle h, int n) throws Throwable { return (int) h.invokeExact(n); }
    public static int callExactInv(MethodHandle inv, MethodHandle tgt, int a, int b, int c) throws Throwable {
        return (int) inv.invokeExact(tgt, a, b, c);
    }

    public static int runVarHandleAndMhCombinators() throws Throwable {
        MethodHandles.Lookup l = MethodHandles.lookup();
        Holder h = new Holder();
        int acc = 0;

        // 1. VarHandle across ALL access modes (Opaque, Acquire/Release, CAS, CAE, WeakCAS,
        //    getAndSet, getAndAdd, getAndBitwiseOr/And/Xor) on instance, static, array, and ByteArrayView!
        VarHandle vhI = l.findVarHandle(Holder.class, "iv", int.class);
        VarHandle vhJ = l.findVarHandle(Holder.class, "jv", long.class);
        VarHandle vhF = l.findVarHandle(Holder.class, "fv", float.class);
        VarHandle vhD = l.findVarHandle(Holder.class, "dv", double.class);
        VarHandle vhB = l.findVarHandle(Holder.class, "bv", byte.class);
        VarHandle vhS = l.findVarHandle(Holder.class, "sv", short.class);
        VarHandle vhC = l.findVarHandle(Holder.class, "cv", char.class);
        VarHandle vhZ = l.findVarHandle(Holder.class, "zv", boolean.class);
        VarHandle vhO = l.findVarHandle(Holder.class, "ov", Object.class);
        VarHandle vhSI = l.findStaticVarHandle(Holder.class, "siv", int.class);
        VarHandle vhSJ = l.findStaticVarHandle(Holder.class, "sjv", long.class);
        VarHandle vhSO = l.findStaticVarHandle(Holder.class, "sov", Object.class);

        VarHandle vhIntBE = MethodHandles.byteArrayViewVarHandle(int[].class, ByteOrder.BIG_ENDIAN);
        VarHandle vhIntLE = MethodHandles.byteArrayViewVarHandle(int[].class, ByteOrder.LITTLE_ENDIAN);
        VarHandle vhLongBE = MethodHandles.byteArrayViewVarHandle(long[].class, ByteOrder.BIG_ENDIAN);
        VarHandle vhLongLE = MethodHandles.byteArrayViewVarHandle(long[].class, ByteOrder.LITTLE_ENDIAN);
        VarHandle vhShortBE = MethodHandles.byteArrayViewVarHandle(short[].class, ByteOrder.BIG_ENDIAN);
        VarHandle vhCharLE = MethodHandles.byteArrayViewVarHandle(char[].class, ByteOrder.LITTLE_ENDIAN);
        VarHandle vhFloatBE = MethodHandles.byteArrayViewVarHandle(float[].class, ByteOrder.BIG_ENDIAN);
        VarHandle vhDoubleLE = MethodHandles.byteArrayViewVarHandle(double[].class, ByteOrder.LITTLE_ENDIAN);
        byte[] viewBuf = new byte[32];

        for (int i = 0; i < 400; i++) {
            vhI.setOpaque(h, i);
            acc += (int) vhI.getOpaque(h) & 3;
            vhI.setRelease(h, i + 1);
            acc += (int) vhI.getAcquire(h) & 3;
            acc += (int) vhI.compareAndExchange(h, i + 1, i + 2) & 3;
            acc += (int) vhI.compareAndExchangeAcquire(h, i + 2, i + 3) & 3;
            acc += (int) vhI.compareAndExchangeRelease(h, i + 3, i + 4) & 3;
            if (vhI.weakCompareAndSet(h, i + 4, i + 5)) acc++;
            if (vhI.weakCompareAndSetPlain(h, i + 5, i + 6)) acc++;
            if (vhI.weakCompareAndSetAcquire(h, i + 6, i + 7)) acc++;
            if (vhI.weakCompareAndSetRelease(h, i + 7, i + 8)) acc++;
            acc += (int) vhI.getAndSet(h, i) & 3;
            acc += (int) vhI.getAndSetAcquire(h, i + 1) & 3;
            acc += (int) vhI.getAndSetRelease(h, i + 2) & 3;
            acc += (int) vhI.getAndBitwiseOr(h, 1) & 3;
            acc += (int) vhI.getAndBitwiseOrAcquire(h, 2) & 3;
            acc += (int) vhI.getAndBitwiseOrRelease(h, 4) & 3;
            acc += (int) vhI.getAndBitwiseAnd(h, 0xFF) & 3;
            acc += (int) vhI.getAndBitwiseAndAcquire(h, 0x7F) & 3;
            acc += (int) vhI.getAndBitwiseAndRelease(h, 0x3F) & 3;
            acc += (int) vhI.getAndBitwiseXor(h, 3) & 3;
            acc += (int) vhI.getAndBitwiseXorAcquire(h, 5) & 3;
            acc += (int) vhI.getAndBitwiseXorRelease(h, 7) & 3;

            vhJ.setRelease(h, (long) i);
            acc += (int) ((long) vhJ.getAndAdd(h, 2L)) & 3;
            acc += (int) ((long) vhJ.getAndBitwiseOr(h, 1L)) & 3;
            acc += (int) ((long) vhJ.compareAndExchange(h, (long) i + 2L | 1L, (long) i)) & 3;

            vhF.setVolatile(h, (float) i);
            acc += (int) (float) vhF.getVolatile(h) & 3;
            vhD.setVolatile(h, (double) i);
            acc += (int) (double) vhD.getVolatile(h) & 3;
            vhB.setVolatile(h, (byte) i);
            acc += (byte) vhB.getAndBitwiseOr(h, (byte) 1) & 3;
            vhS.setVolatile(h, (short) i);
            acc += (short) vhS.getAndAdd(h, (short) 1) & 3;
            vhC.setVolatile(h, (char) ('A' + (i & 7)));
            acc += (char) vhC.getVolatile(h) & 3;
            vhZ.setVolatile(h, (i & 1) == 0);
            if ((boolean) vhZ.getAndSet(h, true)) acc++;
            vhO.setRelease(h, "v" + (i & 3));
            acc += ((String) vhO.getAcquire(h)).length();

            vhSI.setVolatile(i);
            acc += (int) vhSI.getAndAdd(1) & 3;
            vhSJ.setVolatile((long) i);
            acc += (int) ((long) vhSJ.getAndAdd(1L)) & 3;
            vhSO.compareAndSet("sinit", "snext");
            acc += ((String) vhSO.getVolatile()).length();

            vhIntBE.set(viewBuf, 0, i);
            acc += (int) vhIntBE.get(viewBuf, 0) & 3;
            vhIntLE.set(viewBuf, 4, i + 1);
            acc += (int) vhIntLE.get(viewBuf, 4) & 3;
            vhLongBE.set(viewBuf, 8, (long) i);
            acc += (int) ((long) vhLongBE.get(viewBuf, 8)) & 3;
            vhLongLE.set(viewBuf, 16, (long) i);
            acc += (int) ((long) vhLongLE.get(viewBuf, 16)) & 3;
            vhShortBE.set(viewBuf, 24, (short) i);
            acc += (short) vhShortBE.get(viewBuf, 24) & 3;
            vhCharLE.set(viewBuf, 26, 'Z');
            acc += (char) vhCharLE.get(viewBuf, 26) & 3;
            vhFloatBE.set(viewBuf, 24, 1.5f);
            acc += (int) (float) vhFloatBE.get(viewBuf, 24) & 3;
            vhDoubleLE.set(viewBuf, 24, 2.5);
            acc += (int) (double) vhDoubleLE.get(viewBuf, 24) & 3;
        }
        VarHandle vhArrI = MethodHandles.arrayElementVarHandle(int[].class);
        VarHandle vhArrJ = MethodHandles.arrayElementVarHandle(long[].class);
        VarHandle vhArrO = MethodHandles.arrayElementVarHandle(String[].class);
        int[] aI = new int[4];
        long[] aJ = new long[4];
        String[] aO = new String[] { "a", "b" };
        for (int i = 0; i < 400; i++) {
            vhArrI.setVolatile(aI, 0, i);
            acc += (int) vhArrI.getAndAdd(aI, 0, 2) & 3;
            acc += (int) vhArrI.getAndBitwiseOr(aI, 0, 1) & 3;
            acc += (int) vhArrI.compareAndExchange(aI, 0, (i + 2) | 1, i) & 3;
            vhArrJ.setRelease(aJ, 0, (long) i);
            acc += (int) ((long) vhArrJ.getAndAdd(aJ, 0, 1L)) & 3;
            vhArrO.setVolatile(aO, 0, "x");
            acc += ((String) vhArrO.getAndSet(aO, 0, "y")).length();
        }
        VarHandle.fullFence();
        VarHandle.acquireFence();
        VarHandle.releaseFence();
        VarHandle.loadLoadFence();
        VarHandle.storeStoreFence();

        // 2. Rich MethodHandle combinators hot in Fast-JIT!
        MethodHandle mayThrowMh = l.findStatic(
            VhMhWaveSuite.class, "mayThrow", MethodType.methodType(int.class, int.class));
        MethodHandle handleErrMh = l.findStatic(
            VhMhWaveSuite.class, "handleErr",
            MethodType.methodType(int.class, IllegalArgumentException.class, int.class));
        MethodHandle catchMh = MethodHandles.catchException(mayThrowMh, IllegalArgumentException.class, handleErrMh);

        MethodHandle sum3Mh = l.findStatic(
            VhMhWaveSuite.class, "sum3", MethodType.methodType(int.class, int.class, int.class, int.class));
        MethodHandle spreaderMh = sum3Mh.asSpreader(int[].class, 3);
        MethodHandle varSumMh = l.findStatic(
            VhMhWaveSuite.class, "varSum", MethodType.methodType(int.class, int.class, int[].class));
        MethodHandle collectorMh = varSumMh.asCollector(int[].class, 2);
        MethodHandle countedMh = MethodHandles.countedLoop(
            l.findStatic(VhMhWaveSuite.class, "loopIter", MethodType.methodType(int.class, int.class)),
            l.findStatic(VhMhWaveSuite.class, "loopInit", MethodType.methodType(int.class)),
            l.findStatic(VhMhWaveSuite.class, "loopBody", MethodType.methodType(int.class, int.class, int.class))
        );
        MethodHandle exactInv = MethodHandles.exactInvoker(sum3Mh.type());
        MethodHandle genInv = MethodHandles.invoker(sum3Mh.type());
        MethodHandle spreadInv = MethodHandles.spreadInvoker(sum3Mh.type(), 1);
        MethodHandle throwMh = MethodHandles.throwException(int.class, IllegalStateException.class);
        int[] triple = new int[] { 2, 3, 4 };

        for (int i = 0; i < 400; i++) {
            acc += callCatch(catchMh, (i & 1) == 0 ? i : -i) & 7;
            acc += callSpread(spreaderMh, triple) & 7;
            acc += callCollect(collectorMh, i, 2, 3) & 7;
            acc += callCounted(countedMh, 4) & 7;
            acc += callExactInv(exactInv, sum3Mh, 1, 2, 3) & 7;
            acc += (int) genInv.invoke(sum3Mh, Integer.valueOf(1), Integer.valueOf(2), Integer.valueOf(3)) & 7;
            acc += (int) spreadInv.invoke(sum3Mh, 1, new Object[] { Integer.valueOf(2), Integer.valueOf(3) }) & 7;
            acc += (int) sum3Mh.invokeWithArguments(1, 2, 3) & 7;
        }
        try {
            int ignored = (int) throwMh.invokeExact(new IllegalStateException("mh-throw"));
            acc += ignored;
        } catch (IllegalStateException e) {
            acc += 10;
        }
        return acc;
    }
}
"#;

#[test]
fn sprint_mh_varhandle_and_fast_jit_combinators_coverage() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let src_dir = tmp.path().join("src");
    let cls_dir = tmp.path().join("classes");
    fs::create_dir_all(&src_dir)?;
    fs::create_dir_all(&cls_dir)?;
    let java_file = src_dir.join("VhMhWaveSuite.java");
    fs::write(&java_file, JAVA_VH_MH_WAVE)?;
    let home = common::java::home(JAVA_25_VERSION)?;
    let out = common::java::compile_sources(
        &home,
        &src_dir,
        &cls_dir,
        &[java_file],
        &[],
        None,
        false,
        Duration::from_secs(60),
    )?;
    assert!(
        out.success(),
        "javac VhMhWaveSuite failed:\nstdout: {}\nstderr: {}",
        out.stdout,
        out.stderr
    );

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let config = ConfigurationBuilder::new()
            .java_version(JAVA_25_VERSION)
            .class_path(ClassPath::from(std::slice::from_ref(&cls_dir)))
            .verify_mode(VerifyMode::None)
            .batch_compilation(true)
            .build()?;
        let vm = VM::new(config).await?;
        let res = vm
            .try_invoke(
                "VhMhWaveSuite",
                "runVarHandleAndMhCombinators()I",
                &[] as &[Value],
            )
            .await?
            .as_i32()?;
        assert!(res > 0, "unexpected VhMhWaveSuite result: {res}");
        Ok(())
    })
}
