//! End-to-end multi-threaded JIT, Tier-2, MethodHandle/VarHandle/invokedynamic, exception,
//! allocation, monitor, Register-VM, and virtual-thread coverage suite for `ristretto_vm`.
#![cfg(not(target_family = "wasm"))]
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions in Result-returning tests"
)]

mod common;

use ristretto_classloader::{JAVA_25_VERSION, Value};
use ristretto_gc::{Configuration, GarbageCollector};
use ristretto_vm::{
    ClassPath, ConfigurationBuilder, JavaError, Parameters, Result, ShareMode, Thread, VM,
    VerifyMode,
};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const JAVA_MH_VARHANDLE_INDY: &str = r#"
import java.io.Serializable;
import java.lang.invoke.*;
import java.util.function.*;

public class MhIndySuite {
    public interface Greeter {
        int greet(int x);
    }

    public static class BaseGreeter implements Greeter {
        public int factor;
        public volatile int vField;
        public Object refField;
        public volatile Object vRefField;
        public static int sField = 7;
        public static volatile int vsField = 11;
        public static Object sRefField = "init";

        public BaseGreeter() {
            this.factor = 3;
        }

        public BaseGreeter(int factor) {
            this.factor = factor;
        }

        public BaseGreeter(int factor, Object ref) {
            this.factor = factor;
            this.refField = ref;
        }

        @Override
        public int greet(int x) {
            return x * factor + 1;
        }

        public int superCompute(int x) {
            return x + 17;
        }
    }

    public static class SubGreeter extends BaseGreeter {
        public SubGreeter(int factor) {
            super(factor);
        }

        @Override
        public int superCompute(int x) {
            return x + 99;
        }

        public static MethodHandle findSpecialSuper() throws Throwable {
            MethodHandles.Lookup l = MethodHandles.lookup();
            return l.findSpecial(
                BaseGreeter.class,
                "superCompute",
                MethodType.methodType(int.class, int.class),
                SubGreeter.class
            );
        }
    }

    public static final class TrivialPair {
        public final int a;
        public final long b;
        public final Object c;

        public TrivialPair(int a, long b, Object c) {
            this.a = a;
            this.b = b;
            this.c = c;
        }
    }

    public record DataRec(
        boolean z,
        byte b,
        short s,
        char c,
        int i,
        long j,
        float f,
        double d,
        String label
    ) {}

    public enum Color { RED, GREEN, BLUE }

    @FunctionalInterface
    public interface SerFn extends Serializable {
        int apply(int x);
    }

    public static int addTwo(int a, int b) {
        return a + b;
    }

    public static long addLongs(long a, long b) {
        return a + b;
    }

    public static double addDoubles(double a, double b) {
        return a + b;
    }

    public static void voidSink(int a) {
        sinkAcc += a;
    }

    public static int sinkAcc = 0;

    public static int case0(int sel, int x) { return x + 10; }
    public static int case1(int sel, int x) { return x + 20; }
    public static int case2(int sel, int x) { return x + 30; }
    public static int caseDef(int sel, int x) { return x - sel; }

    public static void vCase0(int sel, int x) { sinkAcc += x + 1; }
    public static void vCase1(int sel, int x) { sinkAcc += x + 2; }
    public static void vCaseDef(int sel, int x) { sinkAcc += x; }

    public static boolean isEven(int x) { return (x & 1) == 0; }
    public static int evenBranch(int x) { return x / 2; }
    public static int oddBranch(int x) { return x * 3 + 1; }

    public static int doubleIt(int x) { return x * 2; }
    public static int combine3(int folded, int a, int b) { return folded + a + b; }
    public static int handleEx(IllegalStateException e, int x) { return x + 77; }
    public static int maybeThrow(int x) {
        if ((x & 15) == 0) throw new IllegalStateException("boom");
        return x;
    }
    public static int cleanupFn(Throwable t, int result, int x) {
        return result + (t == null ? 1 : 2);
    }

    public static int runMethodHandleCombinators(int iters) throws Throwable {
        MethodHandles.Lookup lookup = MethodHandles.lookup();

        // 1. MethodHandles.tableSwitch (int return, void return, constant selector)
        MethodHandle c0 = lookup.findStatic(MhIndySuite.class, "case0", MethodType.methodType(int.class, int.class, int.class));
        MethodHandle c1 = lookup.findStatic(MhIndySuite.class, "case1", MethodType.methodType(int.class, int.class, int.class));
        MethodHandle c2 = lookup.findStatic(MhIndySuite.class, "case2", MethodType.methodType(int.class, int.class, int.class));
        MethodHandle cDef = lookup.findStatic(MhIndySuite.class, "caseDef", MethodType.methodType(int.class, int.class, int.class));
        MethodHandle tSwitch = MethodHandles.tableSwitch(cDef, c0, c1, c2);
        MethodHandle constSwitch = MethodHandles.insertArguments(tSwitch, 0, 1);

        MethodHandle vc0 = lookup.findStatic(MhIndySuite.class, "vCase0", MethodType.methodType(void.class, int.class, int.class));
        MethodHandle vc1 = lookup.findStatic(MhIndySuite.class, "vCase1", MethodType.methodType(void.class, int.class, int.class));
        MethodHandle vcDef = lookup.findStatic(MhIndySuite.class, "vCaseDef", MethodType.methodType(void.class, int.class, int.class));
        MethodHandle vSwitch = MethodHandles.tableSwitch(vcDef, vc0, vc1);

        // 2. guardWithTest (dynamic & constant-folded)
        MethodHandle pred = lookup.findStatic(MhIndySuite.class, "isEven", MethodType.methodType(boolean.class, int.class));
        MethodHandle tBr = lookup.findStatic(MhIndySuite.class, "evenBranch", MethodType.methodType(int.class, int.class));
        MethodHandle fBr = lookup.findStatic(MhIndySuite.class, "oddBranch", MethodType.methodType(int.class, int.class));
        MethodHandle gwt = MethodHandles.guardWithTest(pred, tBr, fBr);
        MethodHandle gwtConst = MethodHandles.insertArguments(gwt, 0, 4);

        // 3. DirectMethodHandles: Interface, Special, Constructor, Accessor, StaticAccessor
        MethodHandle ifaceMh = lookup.findVirtual(Greeter.class, "greet", MethodType.methodType(int.class, int.class));
        MethodHandle specialMh = SubGreeter.findSpecialSuper();
        MethodHandle ctor0 = lookup.findConstructor(BaseGreeter.class, MethodType.methodType(void.class));
        MethodHandle ctor1 = lookup.findConstructor(BaseGreeter.class, MethodType.methodType(void.class, int.class));
        MethodHandle ctor2 = lookup.findConstructor(BaseGreeter.class, MethodType.methodType(void.class, int.class, Object.class));
        MethodHandle getF = lookup.findGetter(BaseGreeter.class, "factor", int.class);
        MethodHandle setF = lookup.findSetter(BaseGreeter.class, "factor", int.class);
        MethodHandle getRef = lookup.findGetter(BaseGreeter.class, "refField", Object.class);
        MethodHandle setRef = lookup.findSetter(BaseGreeter.class, "refField", Object.class);
        MethodHandle getStatic = lookup.findStaticGetter(BaseGreeter.class, "sField", int.class);
        MethodHandle setStatic = lookup.findStaticSetter(BaseGreeter.class, "sField", int.class);
        MethodHandle getStaticRef = lookup.findStaticGetter(BaseGreeter.class, "sRefField", Object.class);
        MethodHandle setStaticRef = lookup.findStaticSetter(BaseGreeter.class, "sRefField", Object.class);

        // 4. Filter, fold, permute, drop, insert, constant, identity, zero, empty, asType, isInstance
        MethodHandle addMh = lookup.findStatic(MhIndySuite.class, "addTwo", MethodType.methodType(int.class, int.class, int.class));
        MethodHandle dblMh = lookup.findStatic(MhIndySuite.class, "doubleIt", MethodType.methodType(int.class, int.class));
        MethodHandle filtered = MethodHandles.filterArguments(addMh, 0, dblMh, dblMh);
        MethodHandle comb3 = lookup.findStatic(MhIndySuite.class, "combine3", MethodType.methodType(int.class, int.class, int.class, int.class));
        MethodHandle folded = MethodHandles.foldArguments(comb3, addMh);
        MethodHandle permuted = MethodHandles.permuteArguments(addMh, MethodType.methodType(int.class, int.class, int.class), 1, 0);
        MethodHandle dropped = MethodHandles.dropArguments(dblMh, 0, String.class);
        MethodHandle constInt = MethodHandles.constant(int.class, 42);
        MethodHandle constObj = MethodHandles.constant(String.class, "constVal");
        MethodHandle idInt = MethodHandles.identity(int.class);
        MethodHandle zeroInt = MethodHandles.zero(int.class);
        MethodHandle zeroLong = MethodHandles.zero(long.class);
        MethodHandle zeroFloat = MethodHandles.zero(float.class);
        MethodHandle zeroDouble = MethodHandles.zero(double.class);
        MethodHandle zeroObj = MethodHandles.zero(String.class);
        MethodHandle emptyVoid = MethodHandles.empty(MethodType.methodType(void.class, int.class));
        MethodHandle boxedAdd = addMh.asType(MethodType.methodType(Integer.class, Integer.class, Integer.class));
        MethodHandle castToStr = MethodHandles.identity(String.class).asType(MethodType.methodType(String.class, Object.class));
        MethodHandle isStrInst = lookup.findVirtual(Class.class, "isInstance", MethodType.methodType(boolean.class, Object.class)).bindTo(String.class);

        // 5. Array MHs
        MethodHandle arrCtor = MethodHandles.arrayConstructor(int[].class);
        MethodHandle arrGet = MethodHandles.arrayElementGetter(int[].class);
        MethodHandle arrSet = MethodHandles.arrayElementSetter(int[].class);
        MethodHandle arrLen = MethodHandles.arrayLength(int[].class);

        // 6. catchException & tryFinally
        MethodHandle mThrow = lookup.findStatic(MhIndySuite.class, "maybeThrow", MethodType.methodType(int.class, int.class));
        MethodHandle hEx = lookup.findStatic(MhIndySuite.class, "handleEx", MethodType.methodType(int.class, IllegalStateException.class, int.class));
        MethodHandle caught = MethodHandles.catchException(mThrow, IllegalStateException.class, hEx);
        MethodHandle cFn = lookup.findStatic(MhIndySuite.class, "cleanupFn", MethodType.methodType(int.class, Throwable.class, int.class, int.class));
        MethodHandle withFinally = MethodHandles.tryFinally(dblMh, cFn);

        // 7. ConstantCallSite, MutableCallSite, VolatileCallSite dynamicInvoker()
        ConstantCallSite ccs = new ConstantCallSite(filtered);
        MethodHandle ccsInv = ccs.dynamicInvoker();
        MutableCallSite mcs = new MutableCallSite(addMh);
        MethodHandle mcsInv = mcs.dynamicInvoker();
        VolatileCallSite vcs = new VolatileCallSite(permuted);
        MethodHandle vcsInv = vcs.dynamicInvoker();

        SubGreeter sub = new SubGreeter(5);
        Greeter greeter = sub;
        int[] scratchArr = (int[]) arrCtor.invokeExact(4);
        int sum = 0;

        for (int i = 0; i < iters; i++) {
            int sel = (i % 5) - 1; // -1, 0, 1, 2, 3
            sum += (int) tSwitch.invokeExact(sel, i);
            sum += (int) constSwitch.invokeExact(i);
            vSwitch.invokeExact(sel, 1);

            sum += (int) gwt.invokeExact(i);
            sum += (int) gwtConst.invokeExact();

            sum += (int) ifaceMh.invokeExact(greeter, i & 7);
            sum += (int) specialMh.invokeExact(sub, i & 7);
            if ((i & 63) == 0) {
                BaseGreeter b0 = (BaseGreeter) ctor0.invokeExact();
                BaseGreeter b1 = (BaseGreeter) ctor1.invokeExact(i & 15);
                BaseGreeter b2 = (BaseGreeter) ctor2.invokeExact(i & 15, (Object) "tag");
                sum += b0.factor + b1.factor + b2.factor;
            }
            setF.invokeExact((BaseGreeter) sub, (i & 7) + 1);
            sum += (int) getF.invokeExact((BaseGreeter) sub);
            setRef.invokeExact((BaseGreeter) sub, (Object) "v");
            Object rf = (Object) getRef.invokeExact((BaseGreeter) sub);
            if (rf != null) sum += 1;
            setStatic.invokeExact(i & 31);
            sum += (int) getStatic.invokeExact();
            setStaticRef.invokeExact((Object) "sr");
            Object srf = (Object) getStaticRef.invokeExact();
            if (srf != null) sum += 1;

            sum += (int) filtered.invokeExact(i & 7, 3);
            sum += (int) folded.invokeExact(i & 7, 2);
            sum += (int) permuted.invokeExact(i & 7, 4);
            sum += (int) dropped.invokeExact("drop", i & 7);
            sum += (int) constInt.invokeExact();
            String cs = (String) constObj.invokeExact();
            sum += cs.length();
            sum += (int) idInt.invokeExact(i & 3);
            sum += (int) zeroInt.invokeExact();
            sum += (int) (long) zeroLong.invokeExact();
            sum += (int) (float) zeroFloat.invokeExact();
            sum += (int) (double) zeroDouble.invokeExact();
            if ((String) zeroObj.invokeExact() == null) sum += 1;
            emptyVoid.invokeExact(i);

            if ((i & 31) == 0) {
                Integer bi = (Integer) boxedAdd.invokeExact(Integer.valueOf(i & 7), Integer.valueOf(2));
                sum += bi.intValue();
                String s = (String) castToStr.invokeExact((Object) "ok");
                sum += s.length();
            }
            boolean isS = (boolean) isStrInst.invokeExact((Object) ((i & 1) == 0 ? "s" : Integer.valueOf(1)));
            if (isS) sum += 1;

            arrSet.invokeExact(scratchArr, i & 3, i);
            sum += (int) arrGet.invokeExact(scratchArr, i & 3);
            sum += (int) arrLen.invokeExact(scratchArr);

            if ((i & 31) == 0) {
                sum += (int) caught.invokeExact(i);
                sum += (int) withFinally.invokeExact(i & 7);
            }

            // Dynamic invokers + target mutation mid-loop
            sum += (int) ccsInv.invokeExact(i & 7, 1);
            if (i == iters / 2) {
                mcs.setTarget(filtered);
                vcs.setTarget(folded);
            }
            sum += (int) mcsInv.invokeExact(i & 7, 2);
            sum += (int) vcsInv.invokeExact(i & 7, 3);

            // Polymorphic invoke (non-exact)
            int invRes = (int) addMh.invoke(i & 7, 1);
            sum += invRes;
        }
        return sum;
    }

    public int vhInt;
    public long vhLong;
    public Object vhRef;
    public static int vhStaticInt;

    public static long runAllVarHandleModes(int iters) throws Throwable {
        MethodHandles.Lookup lookup = MethodHandles.lookup();
        VarHandle vhI = lookup.findVarHandle(MhIndySuite.class, "vhInt", int.class);
        VarHandle vhL = lookup.findVarHandle(MhIndySuite.class, "vhLong", long.class);
        VarHandle vhR = lookup.findVarHandle(MhIndySuite.class, "vhRef", Object.class);
        VarHandle vhS = lookup.findStaticVarHandle(MhIndySuite.class, "vhStaticInt", int.class);
        VarHandle vhArr = MethodHandles.arrayElementVarHandle(int[].class);
        VarHandle vhExact = vhI.withInvokeExactBehavior();

        MhIndySuite holder = new MhIndySuite();
        int[] arr = new int[8];
        long sum = 0;

        for (int i = 0; i < iters; i++) {
            vhI.set(holder, i);
            sum += (int) vhI.get(holder);
            vhExact.set(holder, i + 1);
            sum += (int) vhExact.get(holder);

            vhI.setVolatile(holder, i);
            sum += (int) vhI.getVolatile(holder);
            vhI.setOpaque(holder, i);
            sum += (int) vhI.getOpaque(holder);
            vhI.setRelease(holder, i);
            sum += (int) vhI.getAcquire(holder);

            if (vhI.compareAndSet(holder, i, i + 1)) sum += 1;
            sum += (int) vhI.compareAndExchange(holder, i + 1, i + 2);
            sum += (int) vhI.compareAndExchangeAcquire(holder, i + 2, i + 3);
            sum += (int) vhI.compareAndExchangeRelease(holder, i + 3, i + 4);

            if (vhI.weakCompareAndSetPlain(holder, i + 4, i + 5)) sum += 1;
            if (vhI.weakCompareAndSet(holder, i + 5, i + 6)) sum += 1;
            if (vhI.weakCompareAndSetAcquire(holder, i + 6, i + 7)) sum += 1;
            if (vhI.weakCompareAndSetRelease(holder, i + 7, i + 8)) sum += 1;

            sum += (int) vhI.getAndSet(holder, 1);
            sum += (int) vhI.getAndSetAcquire(holder, 2);
            sum += (int) vhI.getAndSetRelease(holder, 3);

            sum += (int) vhI.getAndAdd(holder, 1);
            sum += (int) vhI.getAndAddAcquire(holder, 1);
            sum += (int) vhI.getAndAddRelease(holder, 1);

            sum += (int) vhI.getAndBitwiseOr(holder, 0x10);
            sum += (int) vhI.getAndBitwiseOrAcquire(holder, 0x20);
            sum += (int) vhI.getAndBitwiseOrRelease(holder, 0x40);

            sum += (int) vhI.getAndBitwiseAnd(holder, 0xFF);
            sum += (int) vhI.getAndBitwiseAndAcquire(holder, 0x7F);
            sum += (int) vhI.getAndBitwiseAndRelease(holder, 0x3F);

            sum += (int) vhI.getAndBitwiseXor(holder, 0x05);
            sum += (int) vhI.getAndBitwiseXorAcquire(holder, 0x0A);
            sum += (int) vhI.getAndBitwiseXorRelease(holder, 0x03);

            // Long, Reference, Static, Array VarHandles + void-discard non-exact call
            vhL.set(holder, (long) i);
            sum += (long) vhL.getAndAdd(holder, 2L);
            vhR.set(holder, "val");
            Object oldR = vhR.getAndSet(holder, "val2");
            if (oldR != null) sum += 1;
            vhS.setVolatile(i);
            sum += (int) vhS.getVolatile();
            vhArr.set(arr, i & 7, i);
            sum += (int) vhArr.getAndAdd(arr, i & 7, 1);
            // Non-exact void discard
            vhI.getAndAdd(holder, 1);
        }
        return sum;
    }

    @FunctionalInterface
    public interface TriCtor {
        TrivialPair create(int a, long b, Object c);
    }

    public static int runModernIndyPatterns(int iters) {
        int sum = 0;
        // Trivial constructor method reference (indy DirectConstructorPlan!)
        TriCtor ctorRef = TrivialPair::new;
        // Stateless lambda (indy ConstantValue!)
        IntUnaryOperator stateless = x -> x * 2 + 1;
        // Serializable lambda
        SerFn serFn = (SerFn) (x -> x + 5);

        DataRec r1 = new DataRec(true, (byte) 1, (short) 2, 'A', 3, 4L, 1.5f, 2.5d, "abc");
        DataRec r2 = new DataRec(true, (byte) 1, (short) 2, 'A', 3, 4L, 1.5f, 2.5d, "abc");
        DataRec r3 = new DataRec(false, (byte) 1, (short) 2, 'B', 9, 4L, 1.5f, 2.5d, null);

        Object[] switchInputs = { "hello", Integer.valueOf(7), r1, new BaseGreeter(2), null, Double.valueOf(3.0) };
        Color[] colors = Color.values();

        for (int i = 0; i < iters; i++) {
            int capI = i & 7;
            long capL = i;
            double capD = 1.5;
            IntUnaryOperator capLambda = x -> x + capI + (int) capL + (int) capD;
            sum += stateless.applyAsInt(i & 15);
            sum += capLambda.applyAsInt(i & 7);
            sum += serFn.apply(i & 7);

            TrivialPair tp = ctorRef.create(i & 7, (long) i, "k");
            sum += tp.a + (int) tp.b;

            // Record ObjectMethods.bootstrap (equals, hashCode, toString)
            if (r1.equals(r2) && !r1.equals(r3)) {
                sum += (r1.hashCode() & 0xFF);
            }
            if ((i & 127) == 0) {
                sum += r1.toString().length() + r3.toString().length();
            }

            // SwitchBootstraps.typeSwitch
            Object obj = switchInputs[i % switchInputs.length];
            int sw = switch (obj) {
                case null -> 0;
                case String s -> s.length();
                case Integer iv -> iv.intValue();
                case DataRec dr -> dr.i();
                case Greeter g -> g.greet(1);
                default -> -1;
            };
            sum += sw;

            // SwitchBootstraps.enumSwitch
            Color c = colors[i % colors.length];
            sum += switch (c) {
                case RED -> 1;
                case GREEN -> 2;
                case BLUE -> 3;
            };

            // StringConcatFactory
            if ((i & 63) == 0) {
                String concat = "i=" + i + ",b=" + true + ",c=" + 'x' + ",l=" + capL + ",d=" + capD + ",n=" + (Object) null;
                sum += concat.length();
            }
        }
        return sum;
    }

    public static int runExtraMhAndConstantBootstraps(int iters) throws Throwable {
        MethodHandles.Lookup lookup = MethodHandles.lookup();
        MethodHandle addMh = lookup.findStatic(MhIndySuite.class, "addTwo", MethodType.methodType(int.class, int.class, int.class));
        MethodHandle dblMh = lookup.findStatic(MhIndySuite.class, "doubleIt", MethodType.methodType(int.class, int.class));
        MethodHandle exactInv = MethodHandles.exactInvoker(MethodType.methodType(int.class, int.class, int.class));
        MethodHandle genInv = MethodHandles.invoker(MethodType.methodType(int.class, int.class, int.class));
        MethodHandle spreadInv = MethodHandles.spreadInvoker(MethodType.methodType(int.class, int.class, int.class), 0);
        MethodHandle filteredRet = MethodHandles.filterReturnValue(addMh, dblMh);
        MethodHandle collected = MethodHandles.collectArguments(addMh, 1, dblMh);
        MethodHandle spreader = addMh.asSpreader(int[].class, 2);
        MethodHandle collector = lookup.findStatic(MhIndySuite.class, "sumArray", MethodType.methodType(int.class, int[].class))
            .asCollector(int[].class, 2);
        MethodHandle thrower = MethodHandles.throwException(int.class, IllegalArgumentException.class);
        MethodHandle loopIters = MethodHandles.identity(int.class);
        MethodHandle loopInit = MethodHandles.dropArguments(MethodHandles.constant(int.class, 0), 0, int.class);
        MethodHandle loopBody = lookup.findStatic(MhIndySuite.class, "loopBody", MethodType.methodType(int.class, int.class, int.class, int.class));
        MethodHandle counted = MethodHandles.countedLoop(loopIters, loopInit, loopBody);

        // ConstantBootstraps
        Object nullC = ConstantBootstraps.nullConstant(lookup, "_", Object.class);
        Class<?> intPrim = ConstantBootstraps.primitiveClass(lookup, "I", Class.class);
        Color red = ConstantBootstraps.enumConstant(lookup, "RED", Color.class);
        Object castInt = ConstantBootstraps.explicitCast(lookup, "_", Integer.class, 42);
        Object invC = ConstantBootstraps.invoke(lookup, "_", int.class, addMh, 10, 20);
        VarHandle fvh = ConstantBootstraps.fieldVarHandle(lookup, "vhInt", VarHandle.class, MhIndySuite.class, int.class);
        VarHandle sfvh = ConstantBootstraps.staticFieldVarHandle(lookup, "vhStaticInt", VarHandle.class, MhIndySuite.class, int.class);
        VarHandle avh = ConstantBootstraps.arrayVarHandle(lookup, "_", VarHandle.class, int[].class);

        int[] pair = new int[] { 3, 4 };
        MhIndySuite inst = new MhIndySuite();
        int sum = (nullC == null ? 1 : 0) + (intPrim == int.class ? 1 : 0) + red.ordinal() + ((Integer) castInt) + ((Integer) invC);

        for (int i = 0; i < iters; i++) {
            sum += (int) exactInv.invokeExact(addMh, i & 7, 2);
            sum += (int) genInv.invoke(addMh, i & 7, 3);
            sum += (int) filteredRet.invokeExact(i & 7, 1);
            sum += (int) collected.invokeExact(i & 7, 2);
            pair[0] = i & 7;
            pair[1] = 5;
            sum += (int) spreader.invokeExact(pair);
            sum += (int) collector.invokeExact(i & 7, 4);
            sum += (int) counted.invokeExact(4);
            fvh.set(inst, i);
            sum += (int) fvh.get(inst);
            sfvh.set(i);
            sum += (int) sfvh.get();
            avh.set(pair, 0, i & 7);
            sum += (int) avh.get(pair, 0);
            if ((i & 127) == 0) {
                sum += (int) spreadInv.invoke(addMh, new Object[] { Integer.valueOf(2), Integer.valueOf(3) });
                try {
                    sum += (int) thrower.invokeExact(new IllegalArgumentException("mh-throw"));
                } catch (IllegalArgumentException e) {
                    sum += 1;
                }
            }
        }
        return sum;
    }

    public static int sumArray(int[] a) {
        int s = 0;
        for (int v : a) s += v;
        return s;
    }

    public static int loopBody(int acc, int idx, int limit) {
        return acc + idx + 1;
    }
}
"#;

const JAVA_TIER2_CHA_EXCEPTIONS_ALLOC: &str = r#"
public class JitTieredSuite {
    public interface Op {
        int eval(int x);
    }

    public static final class Op0 implements Op { public int eval(int x) { return x + 1; } }
    public static final class Op1 implements Op { public int eval(int x) { return x + 2; } }
    public static final class Op2 implements Op { public int eval(int x) { return x + 3; } }
    public static final class Op3 implements Op { public int eval(int x) { return x + 4; } }
    public static final class Op4 implements Op { public int eval(int x) { return x + 5; } }
    public static final class Op5 implements Op { public int eval(int x) { return x + 6; } }
    public static final class Op6 implements Op { public int eval(int x) { return x + 7; } }
    public static final class Op7 implements Op { public int eval(int x) { return x + 8; } }

    public static class MonoBase {
        public int compute(int x) { return x * 2 + 1; }
    }

    public static class LateMonoSub extends MonoBase {
        @Override
        public int compute(int x) { return x * 3 + 2; }
    }

    public static int monoCallSite(MonoBase b, int x) {
        return b.compute(x);
    }

    public static int polyCallSite(Op op, int x) {
        return op.eval(x);
    }

    public static int megaLoop(Op[] ops, int rounds) {
        int sum = 0;
        int len = ops.length;
        for (int r = 0; r < rounds; r++) {
            for (int i = 0; i < len; i++) {
                sum += ops[i].eval(i);
            }
        }
        return sum;
    }

    public static long runTieredChaPolyMegaAndOsr() throws Exception {
        long total = 0;
        // 1. OSR hot loop on very first invocation of a dedicated method
        total += pureOsrHotLoop(25_000);

        // 2. Monomorphic CHA inlining followed by late subclass invalidation
        MonoBase base = new MonoBase();
        for (int i = 0; i < 6_000; i++) {
            total += monoCallSite(base, i & 15);
        }
        // Dynamically load subclass after JIT compiled monoCallSite with CHA single target
        MonoBase late = (MonoBase) Class.forName("JitTieredSuite$LateMonoSub").getDeclaredConstructor().newInstance();
        for (int i = 0; i < 6_000; i++) {
            total += monoCallSite((i & 1) == 0 ? base : late, i & 15);
        }

        // 3. Bimorphic / Polymorphic (2 -> 4 receiver classes)
        Op[] poly = { new Op0(), new Op1(), new Op2(), new Op3() };
        for (int i = 0; i < 12_000; i++) {
            total += polyCallSite(poly[i & 3], i & 7);
        }

        // 4. Megamorphic (8 distinct subclasses with 2 dominant hot receivers: 80% Op0/Op1, 20% Op2..Op7)
        Op[] mega = new Op[40];
        Op o0 = new Op0();
        Op o1 = new Op1();
        Op[] cold = { new Op2(), new Op3(), new Op4(), new Op5(), new Op6(), new Op7() };
        for (int i = 0; i < mega.length; i++) {
            if (i < 16) mega[i] = o0;
            else if (i < 32) mega[i] = o1;
            else mega[i] = cold[i % cold.length];
        }
        total += megaLoop(mega, 1_500);

        // 5. Type checks & array store checks in JIT (final class, interface, 1D/2D arrays)
        total += runTypeAndArrayChecks(3_000);
        return total;
    }

    public static long pureOsrHotLoop(int n) {
        long acc = 0;
        for (int i = 0; i < n; i++) {
            acc += (i * 3L) ^ (i >>> 1);
        }
        return acc;
    }

    public static int runTypeAndArrayChecks(int iters) {
        Object[] inputs = {
            new Op0(),
            new Op1(),
            new MonoBase(),
            "str",
            new int[2],
            new int[2][2],
            new String[2],
            new Object[2][2],
            null
        };
        Object[] objArr = new Object[4];
        CharSequence[] csArr = new CharSequence[4];
        int[][] int2d = new int[2][2];
        int sum = 0;
        for (int i = 0; i < iters; i++) {
            Object v = inputs[i % inputs.length];
            if (v instanceof Op0) sum += 1;
            if (v instanceof Op) sum += 2;
            if (v instanceof MonoBase) sum += 3;
            if (v instanceof CharSequence) sum += 4;
            if (v instanceof Cloneable) sum += 5;
            if (v instanceof int[]) sum += 6;
            if (v instanceof int[][]) sum += 7;
            if (v instanceof String[]) sum += 8;
            if (v instanceof Object[]) sum += 9;
            if (v instanceof Object[][]) sum += 10;

            objArr[i & 3] = v;
            if (v instanceof CharSequence) {
                CharSequence cs = (CharSequence) v;
                csArr[i & 3] = cs;
                sum += cs.length();
            }
            if (v instanceof int[]) {
                int2d[i & 1] = (int[]) v;
            }
            // ArrayStoreException path
            if ((i & 255) == 0) {
                try {
                    Object[] typed = csArr;
                    typed[0] = Integer.valueOf(1);
                } catch (ArrayStoreException e) {
                    sum += 1;
                }
                try {
                    String bad = (String) (Object) Integer.valueOf(i);
                    sum += bad.length();
                } catch (ClassCastException e) {
                    sum += 1;
                }
            }
        }
        return sum;
    }

    public static class CustomBaseEx extends Exception {
        public CustomBaseEx(String msg) { super(msg); }
    }
    public static class CustomSubEx extends CustomBaseEx {
        public CustomSubEx(String msg) { super(msg); }
    }
    public static class UnrelatedEx extends RuntimeException {
        public UnrelatedEx(String msg) { super(msg); }
    }

    public static int divInt(int a, int b) { return a / b; }
    public static int remInt(int a, int b) { return a % b; }
    public static long divLong(long a, long b) { return a / b; }
    public static long remLong(long a, long b) { return a % b; }
    public static int readArr(int[] a, int idx) { return a[idx]; }
    public static int readField(MonoBase b) { return b.compute(1); }

    public static int runFastExceptionsAllocsFieldsAndMonitors() throws Exception {
        int caught = 0;
        int[] smallArr = new int[4];

        // 1. Trigger > 1024 implicit NPE, AIOOBE, and ArithmeticException in JIT to promote fast-throw singletons!
        for (int i = 0; i < 1_150; i++) {
            try {
                caught += readField(i < 50 ? new MonoBase() : null);
            } catch (NullPointerException e) {
                caught += 1;
            }
            try {
                caught += readArr(smallArr, i < 50 ? 0 : 99);
            } catch (ArrayIndexOutOfBoundsException e) {
                caught += 1;
            }
            try {
                caught += divInt(10, i < 50 ? 2 : 0);
            } catch (ArithmeticException e) {
                caught += 1;
            }
            try {
                caught += remInt(10, i < 50 ? 3 : 0);
            } catch (ArithmeticException e) {
                caught += 1;
            }
            try {
                caught += (int) divLong(10L, i < 50 ? 2L : 0L);
            } catch (ArithmeticException e) {
                caught += 1;
            }
            try {
                caught += (int) remLong(10L, i < 50 ? 3L : 0L);
            } catch (ArithmeticException e) {
                caught += 1;
            }
        }

        // 2. Custom exception hierarchy & non-matching catch + athrow null
        for (int i = 0; i < 600; i++) {
            try {
                if ((i & 1) == 0) {
                    throw new CustomSubEx("sub");
                } else {
                    RuntimeException nullEx = null;
                    throw nullEx;
                }
            } catch (UnrelatedEx e) {
                caught -= 100;
            } catch (CustomBaseEx e) {
                caught += 1;
            } catch (NullPointerException e) {
                caught += 1;
            }
        }

        // 3. All primitive newarray, anewarray, multianewarray, negative sizes, and large allocations
        caught += runAllocTests(600);

        // 4. All field types (static, instance, volatile, narrow, wide) + null receiver field access
        caught += runFieldTests(1_000);

        // 5. Multi-threaded monitor contention, inflation, reentrant locks, synchronized methods, wait/notify
        caught += runMonitorContention();

        return caught;
    }

    public static int runAllocTests(int iters) {
        int acc = 0;
        for (int i = 0; i < iters; i++) {
            int n = (i & 3) + 1;
            boolean[] zb = new boolean[n];
            byte[] bb = new byte[n];
            char[] cb = new char[n];
            short[] sb = new short[n];
            int[] ib = new int[n];
            long[] lb = new long[n];
            float[] fb = new float[n];
            double[] db = new double[n];
            String[] ob = new String[n];
            acc += zb.length + bb.length + cb.length + sb.length + ib.length + lb.length + fb.length + db.length + ob.length;

            int[][] m2 = new int[2][n];
            String[][][] m3 = new String[2][2][n];
            acc += m2[1].length + m3[0][1].length;

            if ((i & 127) == 0) {
                // Large arrays hitting LOS / slow alloc path
                int[] bigPrim = new int[4096];
                Object[] bigRef = new Object[4096];
                acc += bigPrim.length + bigRef.length;
                // Negative array sizes for newarray, anewarray, multianewarray
                int neg = -1;
                try { int[] x = new int[neg]; acc += x.length; } catch (NegativeArraySizeException e) { acc += 1; }
                try { String[] x = new String[neg]; acc += x.length; } catch (NegativeArraySizeException e) { acc += 1; }
                try { int[][] x = new int[2][neg]; acc += x.length; } catch (NegativeArraySizeException e) { acc += 1; }
            }
        }
        return acc;
    }

    public boolean fZ; public volatile boolean vfZ;
    public byte fB; public volatile byte vfB;
    public char fC; public volatile char vfC;
    public short fS; public volatile short vfS;
    public int fI; public volatile int vfI;
    public long fJ; public volatile long vfJ;
    public float fF; public volatile float vfF;
    public double fD; public volatile double vfD;
    public Object fO; public volatile Object vfO;

    public static boolean sZ; public static volatile boolean vsZ;
    public static byte sB; public static volatile byte vsB;
    public static char sC; public static volatile char vsC;
    public static short sS; public static volatile short vsS;
    public static int sI; public static volatile int vsI;
    public static long sJ; public static volatile long vsJ;
    public static float sF; public static volatile float vsF;
    public static double sD; public static volatile double vsD;
    public static Object sO; public static volatile Object vsO;

    public static int runFieldTests(int iters) {
        JitTieredSuite o = new JitTieredSuite();
        int acc = 0;
        for (int i = 0; i < iters; i++) {
            o.fZ = (i & 1) == 0; o.vfZ = o.fZ;
            o.fB = (byte) i; o.vfB = o.fB;
            o.fC = (char) i; o.vfC = o.fC;
            o.fS = (short) i; o.vfS = o.fS;
            o.fI = i; o.vfI = o.fI;
            o.fJ = i * 2L; o.vfJ = o.fJ;
            o.fF = i * 0.5f; o.vfF = o.fF;
            o.fD = i * 0.25d; o.vfD = o.fD;
            o.fO = "x"; o.vfO = o.fO;

            sZ = o.fZ; vsZ = sZ;
            sB = o.fB; vsB = sB;
            sC = o.fC; vsC = sC;
            sS = o.fS; vsS = sS;
            sI = o.fI; vsI = sI;
            sJ = o.fJ; vsJ = sJ;
            sF = o.fF; vsF = sF;
            sD = o.fD; vsD = sD;
            sO = o.fO; vsO = sO;

            acc += (o.vfZ ? 1 : 0) + o.vfB + o.vfC + o.vfS + o.vfI + (int) o.vfJ + (int) o.vfF + (int) o.vfD;
            acc += (vsZ ? 1 : 0) + vsB + vsC + vsS + vsI + (int) vsJ + (int) vsF + (int) vsD;
            if (o.vfO != null && vsO != null) acc += 1;

            if ((i & 255) == 0) {
                JitTieredSuite nil = null;
                try { acc += nil.fI; } catch (NullPointerException e) { acc += 1; }
                try { nil.fI = 1; } catch (NullPointerException e) { acc += 1; }
            }
        }
        return acc;
    }

    private static int syncCounter = 0;
    public static synchronized void incStaticSync() {
        syncCounter++;
    }
    public synchronized int incInstanceSync(int v) {
        return v + 1;
    }

    public static int runMonitorContention() throws InterruptedException {
        final Object lock = new Object();
        final JitTieredSuite inst = new JitTieredSuite();
        final int[] shared = new int[1];

        Runnable worker = () -> {
            for (int i = 0; i < 400; i++) {
                synchronized (lock) {
                    synchronized (lock) { // reentrant
                        shared[0]++;
                    }
                }
                incStaticSync();
                inst.incInstanceSync(i);
            }
        };

        Thread t1 = new Thread(worker, "mon-1");
        Thread t2 = new Thread(worker, "mon-2");
        t1.start();
        t2.start();
        t1.join();
        t2.join();

        // Wait / notifyAll roundtrip
        final Object cond = new Object();
        final boolean[] ready = new boolean[1];
        Thread waiter = new Thread(() -> {
            synchronized (cond) {
                while (!ready[0]) {
                    try {
                        cond.wait(20);
                    } catch (InterruptedException ignored) {
                        return;
                    }
                }
            }
        }, "mon-waiter");
        waiter.start();
        Thread.sleep(5);
        synchronized (cond) {
            ready[0] = true;
            cond.notifyAll();
        }
        waiter.join();

        return shared[0] + syncCounter;
    }

    public static int runVirtualThreadsAndContinuations() throws Exception {
        final Object vlock = new Object();
        final int[] count = new int[1];
        Thread[] vts = new Thread[4];
        for (int t = 0; t < vts.length; t++) {
            vts[t] = Thread.ofVirtual().start(() -> {
                for (int i = 0; i < 50; i++) {
                    synchronized (vlock) {
                        count[0]++;
                    }
                    Thread.yield();
                }
            });
        }
        for (Thread vt : vts) {
            vt.join();
        }

        // Virtual thread Object.wait + notify
        final Object wlock = new Object();
        final boolean[] done = new boolean[1];
        Thread vtWaiter = Thread.ofVirtual().start(() -> {
            synchronized (wlock) {
                while (!done[0]) {
                    try {
                        wlock.wait(20);
                    } catch (InterruptedException e) {
                        return;
                    }
                }
                count[0] += 10;
            }
        });
        Thread.sleep(5);
        synchronized (wlock) {
            done[0] = true;
            wlock.notifyAll();
        }
        vtWaiter.join();

        // Virtual thread interrupted while waiting
        final Object ilock = new Object();
        final boolean[] caughtInterrupt = new boolean[1];
        Thread vtInt = Thread.ofVirtual().start(() -> {
            synchronized (ilock) {
                try {
                    ilock.wait(500);
                } catch (InterruptedException e) {
                    caughtInterrupt[0] = true;
                }
            }
        });
        Thread.sleep(5);
        vtInt.interrupt();
        vtInt.join();
        return count[0] + (caughtInterrupt[0] ? 1 : 0);
    }

    public static long runAllPrimitiveAluConvCmpSwitchAndArrayFaults(int iters) {
        long acc = 0;
        boolean[] za = new boolean[2];
        byte[] ba = new byte[2];
        char[] ca = new char[2];
        short[] sa = new short[2];
        int[] ia = new int[2];
        long[] la = new long[2];
        float[] fa = new float[2];
        double[] da = new double[2];
        Object[] oa = new Object[2];

        for (int i = 0; i < iters; i++) {
            int x = i + 1;
            long lx = x * 3L;
            float fx = x * 1.25f;
            double dx = x * 0.75d;

            // Shifts, bitwise, neg, rem, INT_MIN / -1, LONG_MIN / -1
            acc += (x << (i & 31)) + (x >> (i & 31)) + (x >>> (i & 31));
            acc += (lx << (i & 63)) + (lx >> (i & 63)) + (lx >>> (i & 63));
            acc += (x & 0x55) | (x ^ 0xAA);
            acc += (lx & 0x55L) | (lx ^ 0xAAL);
            acc += (-x) + (-lx);
            acc += (long) (-fx) + (long) (-dx);
            acc += (long) (fx % 2.5f) + (long) (dx % 1.5d);
            acc += (long) (fx / 2.5f) + (long) (dx / 1.5d);

            // All primitive conversions
            byte b = (byte) x;
            char c = (char) x;
            short s = (short) x;
            float i2f = (float) x;
            double i2d = (double) x;
            int l2i = (int) lx;
            float l2f = (float) lx;
            double l2d = (double) lx;
            int f2i = (int) fx;
            long f2l = (long) fx;
            double f2d = (double) fx;
            int d2i = (int) dx;
            long d2l = (long) dx;
            float d2f = (float) dx;
            acc += b + c + s + l2i + f2i + (int) f2l + d2i + (int) d2l + (int) (i2f + i2d + l2f + l2d + f2d + d2f);

            // NaN comparisons (fcmpl/fcmpg/dcmpl/dcmpg) & lcmp
            float fn = (i & 1) == 0 ? Float.NaN : fx;
            double dn = (i & 1) == 0 ? Double.NaN : dx;
            if (fn < 1.0f) acc += 1;
            if (fn > 1.0f) acc += 2;
            if (dn < 1.0d) acc += 3;
            if (dn > 1.0d) acc += 4;
            if (lx < 10L) acc += 5;
            if (lx > 10L) acc += 6;

            // Dense tableswitch
            switch (i & 7) {
                case 0 -> acc += 10;
                case 1 -> acc += 20;
                case 2 -> acc += 30;
                case 3 -> acc += 40;
                case 4 -> acc += 50;
                default -> acc += 60;
            }
            // Sparse lookupswitch
            switch ((i & 3) * 1000) {
                case 0 -> acc += 1;
                case 1000 -> acc += 2;
                case 2000 -> acc += 3;
                default -> acc += 4;
            }

            // All 8 primitive array loads/stores + ref array
            int idx = i & 1;
            za[idx] = idx == 0; ba[idx] = b; ca[idx] = c; sa[idx] = s;
            ia[idx] = x; la[idx] = lx; fa[idx] = fx; da[idx] = dx; oa[idx] = "v";
            acc += (za[idx] ? 1 : 0) + ba[idx] + ca[idx] + sa[idx] + ia[idx] + la[idx] + (long) fa[idx] + (long) da[idx];
            if (oa[idx] != null) acc += 1;

            if (i == iters - 1) {
                int minI = Integer.MIN_VALUE;
                long minL = Long.MIN_VALUE;
                int neg1 = -1;
                long neg1L = -1L;
                acc += (minI / neg1) + (minI % neg1) + (minL / neg1L) + (minL % neg1L);

                // OOB & NPE on all array types
                try { acc += za[9] ? 1 : 0; } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
                try { acc += ba[9]; } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
                try { acc += ca[9]; } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
                try { acc += sa[9]; } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
                try { acc += ia[9]; } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
                try { acc += la[9]; } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
                try { acc += (long) fa[9]; } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
                try { acc += (long) da[9]; } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
                try { acc += oa[9] == null ? 0 : 1; } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
                try { za[9] = true; } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
                try { ba[9] = 1; } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
                try { ca[9] = 1; } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
                try { sa[9] = 1; } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
                try { ia[9] = 1; } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
                try { la[9] = 1; } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
                try { fa[9] = 1f; } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
                try { da[9] = 1d; } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
                try { oa[9] = "x"; } catch (ArrayIndexOutOfBoundsException e) { acc += 1; }
            }
        }
        return acc;
    }
}
"#;

fn compile_coverage_fixtures() -> Result<PathBuf> {
    static FIXTURE_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
    let mut guard = FIXTURE_DIR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(dir) = guard.as_ref() {
        return Ok(dir.clone());
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let base = root.join(format!("../target/vm-core-cov-{}", std::process::id()));
    let src_dir = base.join("src");
    let cls_dir = base.join("classes");
    fs::create_dir_all(&src_dir)?;
    fs::create_dir_all(&cls_dir)?;
    let f1 = src_dir.join("MhIndySuite.java");
    let f2 = src_dir.join("JitTieredSuite.java");
    let f3 = src_dir.join("AdvancedVmSuite.java");
    let f4 = src_dir.join("InstanceMain.java");
    fs::write(&f1, JAVA_MH_VARHANDLE_INDY)?;
    fs::write(&f2, JAVA_TIER2_CHA_EXCEPTIONS_ALLOC)?;
    fs::write(&f3, JAVA_ADVANCED_VM_SUITE)?;
    fs::write(&f4, JAVA_INSTANCE_MAIN)?;
    let home = common::java::home(JAVA_25_VERSION)?;
    let output = common::java::compile_sources(
        &home,
        &src_dir,
        &cls_dir,
        &[f1, f2, f3, f4],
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
fn jit_method_handles_varhandles_and_indy_coverage() -> Result<()> {
    let classes = compile_coverage_fixtures()?;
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
            .build()?;
        let vm = VM::new(config).await?;
        assert!(vm.is_jit_enabled(), "JIT must be enabled");

        let mh_sum = vm
            .try_invoke(
                "MhIndySuite",
                "runMethodHandleCombinators(I)I",
                &[Value::Int(2_500)],
            )
            .await?
            .as_i32()?;
        assert_ne!(mh_sum, 0);

        let vh_sum = vm
            .try_invoke(
                "MhIndySuite",
                "runAllVarHandleModes(I)J",
                &[Value::Int(2_500)],
            )
            .await?
            .as_i64()?;
        assert_ne!(vh_sum, 0);

        let indy_sum = vm
            .try_invoke(
                "MhIndySuite",
                "runModernIndyPatterns(I)I",
                &[Value::Int(2_500)],
            )
            .await?
            .as_i32()?;
        assert_ne!(indy_sum, 0);

        let extra_mh = vm
            .try_invoke(
                "MhIndySuite",
                "runExtraMhAndConstantBootstraps(I)I",
                &[Value::Int(1_500)],
            )
            .await?
            .as_i32()?;
        assert_ne!(extra_mh, 0);
        Ok(())
    })
}

#[test]
fn jit_tiered_cha_poly_mega_osr_and_exceptions_coverage() -> Result<()> {
    let classes = compile_coverage_fixtures()?;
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
            .build()?;
        let vm = VM::new(config).await?;
        assert!(vm.is_jit_enabled(), "JIT must be enabled");

        let tiered_total = vm
            .try_invoke(
                "JitTieredSuite",
                "runTieredChaPolyMegaAndOsr()J",
                &[] as &[Value],
            )
            .await?
            .as_i64()?;
        assert_ne!(tiered_total, 0);

        let exc_total = vm
            .try_invoke(
                "JitTieredSuite",
                "runFastExceptionsAllocsFieldsAndMonitors()I",
                &[] as &[Value],
            )
            .await?
            .as_i32()?;
        assert!(exc_total > 5_000);

        let alu = vm
            .try_invoke(
                "JitTieredSuite",
                "runAllPrimitiveAluConvCmpSwitchAndArrayFaults(I)J",
                &[Value::Int(2_500)],
            )
            .await?
            .as_i64()?;
        assert_ne!(alu, 0);
        Ok(())
    })
}

#[test]
fn interpreter_reg_vm_verification_and_virtual_threads_coverage() -> Result<()> {
    let classes = compile_coverage_fixtures()?;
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
            .verify_mode(VerifyMode::All)
            .interpreted(true)
            .build()?;
        let vm = VM::new(config).await?;

        let mh_sum = vm
            .try_invoke(
                "MhIndySuite",
                "runMethodHandleCombinators(I)I",
                &[Value::Int(120)],
            )
            .await?
            .as_i32()?;
        assert_ne!(mh_sum, 0);

        let vh_sum = vm
            .try_invoke("MhIndySuite", "runAllVarHandleModes(I)J", &[Value::Int(80)])
            .await?
            .as_i64()?;
        assert_ne!(vh_sum, 0);

        let indy_sum = vm
            .try_invoke(
                "MhIndySuite",
                "runModernIndyPatterns(I)I",
                &[Value::Int(150)],
            )
            .await?
            .as_i32()?;
        assert_ne!(indy_sum, 0);

        let checks = vm
            .try_invoke(
                "JitTieredSuite",
                "runTypeAndArrayChecks(I)I",
                &[Value::Int(150)],
            )
            .await?
            .as_i32()?;
        assert!(checks > 0);

        let extra_mh = vm
            .try_invoke(
                "MhIndySuite",
                "runExtraMhAndConstantBootstraps(I)I",
                &[Value::Int(80)],
            )
            .await?
            .as_i32()?;
        assert_ne!(extra_mh, 0);

        let alu = vm
            .try_invoke(
                "JitTieredSuite",
                "runAllPrimitiveAluConvCmpSwitchAndArrayFaults(I)J",
                &[Value::Int(150)],
            )
            .await?
            .as_i64()?;
        assert_ne!(alu, 0);

        let vt = vm
            .try_invoke(
                "JitTieredSuite",
                "runVirtualThreadsAndContinuations()I",
                &[] as &[Value],
            )
            .await?
            .as_i32()?;
        assert!(vt >= 210);
        Ok(())
    })
}

const JAVA_INSTANCE_MAIN: &str = "
public class InstanceMain {
    public static int ran = 0;

    void main() {
        ran = 77;
    }
}
";

const JAVA_ADVANCED_VM_SUITE: &str = r#"
import java.io.InputStream;
import java.lang.invoke.*;
import java.util.concurrent.atomic.AtomicInteger;

public class AdvancedVmSuite {
    public static final AtomicInteger mainDone = new AtomicInteger(0);
    public static final AtomicInteger shutdownRan = new AtomicInteger(0);

    public static void main(String[] args) throws Exception {
        Thread worker = new Thread(() -> {
            try {
                Thread.sleep(25);
            } catch (InterruptedException ignored) {}
            mainDone.addAndGet(args.length + 10);
        }, "cov-non-daemon");
        worker.setDaemon(false);
        worker.start();

        Thread daemon = new Thread(() -> {
            try {
                Thread.sleep(60_000);
            } catch (InterruptedException ignored) {}
        }, "cov-daemon");
        daemon.setDaemon(true);
        daemon.start();

        Runtime.getRuntime().addShutdownHook(new Thread(() -> shutdownRan.incrementAndGet()));
    }

    public static int ping() {
        return 42;
    }

    // --- 1. Phase-shifting megamorphic dispatch (T1 -> T3 -> T2 Reprofile -> T4 Final) + PIC heal ---
    public interface PhaseOp {
        int eval(int x);
    }
    public static class P0 implements PhaseOp { public int eval(int x) { return x + 1; } }
    public static class P1 implements PhaseOp { public int eval(int x) { return x + 2; } }
    public static class P2 implements PhaseOp { public int eval(int x) { return x + 3; } }
    public static class P3 implements PhaseOp { public int eval(int x) { return x + 4; } }
    public static class P4 implements PhaseOp { public int eval(int x) { return x + 5; } }
    public static class P5 implements PhaseOp { public int eval(int x) { return x + 6; } }
    public static class P6 implements PhaseOp { public int eval(int x) { return x + 7; } }
    public static class P7 implements PhaseOp { public int eval(int x) { return x + 8; } }

    public static long evalMegaPhase(PhaseOp[] ops, int rounds) {
        long acc = 0;
        int len = ops.length;
        for (int r = 0; r < rounds; r++) {
            for (int i = 0; i < len; i++) {
                acc += ops[i].eval(i);
            }
        }
        return acc;
    }

    public static long evalPicHeal(PhaseOp[] ops, int rounds) {
        long acc = 0;
        for (int r = 0; r < rounds; r++) {
            for (int i = 0; i < ops.length; i++) {
                acc += ops[i].eval(r & 7);
            }
        }
        return acc;
    }

    public static long runPhaseShiftMega() throws InterruptedException {
        PhaseOp p0 = new P0(), p1 = new P1(), p2 = new P2(), p3 = new P3();
        PhaseOp p4 = new P4(), p5 = new P5(), p6 = new P6(), p7 = new P7();

        // Phase 1: 8 distinct subclasses (megamorphic), heavily weighted to p0/p1 -> >16,384 calls -> Tier-3
        PhaseOp[] phase1 = new PhaseOp[20];
        for (int i = 0; i < 7; i++) phase1[i] = p0;
        for (int i = 7; i < 14; i++) phase1[i] = p1;
        phase1[14] = p2; phase1[15] = p3; phase1[16] = p4;
        phase1[17] = p5; phase1[18] = p6; phase1[19] = p7;
        long total = evalMegaPhase(phase1, 2_000); // 40,000 calls
        Thread.sleep(60);

        // Phase 2: shift entirely to p4/p5 (100% miss against Tier-3's p0/p1 inline guards -> >800,000 -> Reprofile)
        PhaseOp[] phase2 = new PhaseOp[20];
        for (int i = 0; i < 10; i++) phase2[i] = p4;
        for (int i = 10; i < 20; i++) phase2[i] = p5;
        total += evalMegaPhase(phase2, 50_000); // 1,000,000 calls
        Thread.sleep(60);

        // Phase 3: Reprofile phase (>350,000 calls -> Tier-4 Final)
        total += evalMegaPhase(phase2, 22_000); // 440,000 calls
        Thread.sleep(60);

        // Phase 4: Execute settled Tier-4 code
        total += evalMegaPhase(phase2, 1_000);

        // Bimorphic PIC miss healing: warm monomorphic -> Tier-2 -> introduce second receiver
        PhaseOp[] mono = new PhaseOp[] { p0, p0, p0, p0 };
        total += evalPicHeal(mono, 1_000);
        Thread.sleep(50);
        PhaseOp[] bi = new PhaseOp[] { p0, p1, p0, p1 };
        total += evalPicHeal(bi, 2_000);
        Thread.sleep(40);
        total += evalPicHeal(bi, 500);
        return total;
    }

    // --- 2. Deep nested thin locks (>8 slots), A->B->A reentry, outer lock contention + GC/detach inflation ---
    public static int nestedNineSync(Object[] locks, int iters) {
        int acc = 0;
        for (int i = 0; i < iters; i++) {
            // Reentrant outer thin lock A -> B -> A
            synchronized (locks[0]) {
                synchronized (locks[1]) {
                    synchronized (locks[0]) {
                        acc += 1;
                    }
                }
            }
            // 9 distinct nested monitors exceeds THIN_LOCK_PREV_SLOTS (8) -> triggers bottom-to-top inflation
            synchronized (locks[0]) {
                synchronized (locks[1]) {
                    synchronized (locks[2]) {
                        synchronized (locks[3]) {
                            synchronized (locks[4]) {
                                synchronized (locks[5]) {
                                    synchronized (locks[6]) {
                                        synchronized (locks[7]) {
                                            synchronized (locks[8]) {
                                                acc += 2;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        return acc;
    }

    public static int holdOuterWithSafepointAndDetach(Object a, Object b, Object c, boolean[] flag) throws InterruptedException {
        int acc = 0;
        synchronized (a) {
            synchronized (b) {
                synchronized (c) {
                    // Busy work with safepoint polls while another thread contends on outer lock `a`
                    for (int i = 0; i < 40_000; i++) {
                        acc += (i & 3);
                        if (i == 10_000) {
                            System.gc();
                        }
                    }
                    // Blocking/detach call while holding thin locks triggers detach_inflate_all_hook
                    Thread.sleep(5);
                }
            }
        }
        return acc;
    }

    public static int runNestedThinLocksAndInflation() throws InterruptedException {
        Object[] locks = new Object[9];
        for (int i = 0; i < locks.length; i++) locks[i] = new Object();
        int total = nestedNineSync(locks, 400);

        final Object a = new Object(), b = new Object(), c = new Object();
        final boolean[] started = new boolean[1];
        // Warm up JIT for holdOuterWithSafepointAndDetach
        for (int i = 0; i < 40; i++) {
            synchronized (a) {
                synchronized (b) {
                    synchronized (c) {
                        total += i & 1;
                    }
                }
            }
        }
        Thread contender = new Thread(() -> {
            try { Thread.sleep(2); } catch (InterruptedException ignored) {}
            synchronized (a) {
                started[0] = true;
            }
        }, "outer-contender");
        contender.start();
        total += holdOuterWithSafepointAndDetach(a, b, c, started);
        contender.join();
        return total + (started[0] ? 1 : 0);
    }

    // --- 3. Custom Sync + Async Intrinsics & Pure Leaf Math/Float/Double/Monitor Intrinsics ---
    public static native double syncCompute(int a, long b, float c, double d, String s);
    public static native float syncFloat(float x);
    public static native long syncLong(long x);
    public static native Object syncObj(Object x);
    public static native void syncVoid(int x);
    public static native int syncFail(int x);
    public static native int asyncCompute(int a, int b);

    public static long runCustomIntrinsicsAndMathFast(int iters) {
        long acc = 0;
        Object lock = new Object();
        for (int i = 0; i < iters; i++) {
            double d = syncCompute(i, i * 2L, i * 0.5f, i * 0.25d, "ok");
            float f = syncFloat(i * 1.25f);
            long l = syncLong(i * 3L);
            Object o = syncObj("ref");
            syncVoid(i);
            int a = asyncCompute(i, 7);

            // Pure no-GC leaf intrinsics with float/double/int/long args (decode_borrowed_args)
            double m = Math.sin(i * 0.01) + Math.cos(i * 0.01) + Math.pow(1.01, (i & 7));
            float fm = Math.fma(1.5f, 2.0f, 0.5f);
            int fb = Float.floatToRawIntBits(f + fm);
            long db = Double.doubleToRawLongBits(d + m);
            acc += (long) d + (long) f + l + a + fb + db + (o != null ? 1 : 0);

            // may_touch_monitors intrinsic inside thin lock
            synchronized (lock) {
                if (Thread.holdsLock(lock)) {
                    acc += 1;
                }
            }

            if ((i & 255) == 0) {
                try {
                    syncFail(i);
                } catch (IllegalArgumentException e) {
                    acc += 13;
                }
            }
        }
        return acc;
    }

    // --- 4. All 9 field types via MethodHandle getters/setters + Custom CallSite + Interface MH errors ---
    public boolean mhZ; public byte mhB; public char mhC; public short mhS;
    public int mhI; public long mhJ; public float mhF; public double mhD; public Object mhO;
    public volatile int mhVI;
    public static boolean smZ; public static byte smB; public static char smC; public static short smS;
    public static int smI; public static long smJ; public static float smF; public static double smD; public static Object smO;
    public static volatile int smVI;

    public static class MyCustomCallSite extends MutableCallSite {
        public MyCustomCallSite(MethodHandle initial) {
            super(initial);
        }
    }

    public static int addTen(int x) { return x + 10; }
    public static int addTwenty(int x) { return x + 20; }

    public static long runAllFieldMhAndCustomCallSite(int iters) throws Throwable {
        MethodHandles.Lookup l = MethodHandles.lookup();
        Class<?> c = AdvancedVmSuite.class;

        MethodHandle gZ = l.findGetter(c, "mhZ", boolean.class), sZ = l.findSetter(c, "mhZ", boolean.class);
        MethodHandle gB = l.findGetter(c, "mhB", byte.class), sB = l.findSetter(c, "mhB", byte.class);
        MethodHandle gC = l.findGetter(c, "mhC", char.class), sC = l.findSetter(c, "mhC", char.class);
        MethodHandle gS = l.findGetter(c, "mhS", short.class), sS = l.findSetter(c, "mhS", short.class);
        MethodHandle gI = l.findGetter(c, "mhI", int.class), sI = l.findSetter(c, "mhI", int.class);
        MethodHandle gJ = l.findGetter(c, "mhJ", long.class), sJ = l.findSetter(c, "mhJ", long.class);
        MethodHandle gF = l.findGetter(c, "mhF", float.class), sF = l.findSetter(c, "mhF", float.class);
        MethodHandle gD = l.findGetter(c, "mhD", double.class), sD = l.findSetter(c, "mhD", double.class);
        MethodHandle gO = l.findGetter(c, "mhO", Object.class), sO = l.findSetter(c, "mhO", Object.class);
        MethodHandle gVI = l.findGetter(c, "mhVI", int.class), sVI = l.findSetter(c, "mhVI", int.class);

        MethodHandle sgZ = l.findStaticGetter(c, "smZ", boolean.class), ssZ = l.findStaticSetter(c, "smZ", boolean.class);
        MethodHandle sgB = l.findStaticGetter(c, "smB", byte.class), ssB = l.findStaticSetter(c, "smB", byte.class);
        MethodHandle sgC = l.findStaticGetter(c, "smC", char.class), ssC = l.findStaticSetter(c, "smC", char.class);
        MethodHandle sgS = l.findStaticGetter(c, "smS", short.class), ssS = l.findStaticSetter(c, "smS", short.class);
        MethodHandle sgI = l.findStaticGetter(c, "smI", int.class), ssI = l.findStaticSetter(c, "smI", int.class);
        MethodHandle sgJ = l.findStaticGetter(c, "smJ", long.class), ssJ = l.findStaticSetter(c, "smJ", long.class);
        MethodHandle sgF = l.findStaticGetter(c, "smF", float.class), ssF = l.findStaticSetter(c, "smF", float.class);
        MethodHandle sgD = l.findStaticGetter(c, "smD", double.class), ssD = l.findStaticSetter(c, "smD", double.class);
        MethodHandle sgO = l.findStaticGetter(c, "smO", Object.class), ssO = l.findStaticSetter(c, "smO", Object.class);
        MethodHandle sgVI = l.findStaticGetter(c, "smVI", int.class), ssVI = l.findStaticSetter(c, "smVI", int.class);

        MethodHandle mh10 = l.findStatic(c, "addTen", MethodType.methodType(int.class, int.class));
        MethodHandle mh20 = l.findStatic(c, "addTwenty", MethodType.methodType(int.class, int.class));
        MyCustomCallSite customCs = new MyCustomCallSite(mh10);
        MethodHandle customInv = customCs.dynamicInvoker();

        MethodHandle ifaceMh = l.findVirtual(PhaseOp.class, "eval", MethodType.methodType(int.class, int.class));
        MethodHandle ifaceAsObj = ifaceMh.asType(MethodType.methodType(int.class, Object.class, int.class));
        PhaseOp okOp = new P0();

        AdvancedVmSuite inst = new AdvancedVmSuite();
        long acc = 0;
        for (int i = 0; i < iters; i++) {
            sZ.invokeExact(inst, (i & 1) == 0);
            sB.invokeExact(inst, (byte) i);
            sC.invokeExact(inst, (char) i);
            sS.invokeExact(inst, (short) i);
            sI.invokeExact(inst, i);
            sJ.invokeExact(inst, i * 2L);
            sF.invokeExact(inst, i * 0.5f);
            sD.invokeExact(inst, i * 0.25d);
            sO.invokeExact(inst, (Object) "v");
            sVI.invokeExact(inst, i + 1);

            boolean bz = (boolean) gZ.invokeExact(inst);
            byte bb = (byte) gB.invokeExact(inst);
            char bc = (char) gC.invokeExact(inst);
            short bs = (short) gS.invokeExact(inst);
            int bi = (int) gI.invokeExact(inst);
            long bj = (long) gJ.invokeExact(inst);
            float bf = (float) gF.invokeExact(inst);
            double bd = (double) gD.invokeExact(inst);
            Object bo = (Object) gO.invokeExact(inst);
            int bvi = (int) gVI.invokeExact(inst);

            ssZ.invokeExact(bz);
            ssB.invokeExact(bb);
            ssC.invokeExact(bc);
            ssS.invokeExact(bs);
            ssI.invokeExact(bi);
            ssJ.invokeExact(bj);
            ssF.invokeExact(bf);
            ssD.invokeExact(bd);
            ssO.invokeExact(bo);
            ssVI.invokeExact(bvi);

            acc += ((boolean) sgZ.invokeExact() ? 1 : 0)
                + (byte) sgB.invokeExact()
                + (char) sgC.invokeExact()
                + (short) sgS.invokeExact()
                + (int) sgI.invokeExact()
                + (long) sgJ.invokeExact()
                + (long) (float) sgF.invokeExact()
                + (long) (double) sgD.invokeExact()
                + ((Object) sgO.invokeExact() != null ? 1 : 0)
                + (int) sgVI.invokeExact();

            if (i == iters / 2) {
                customCs.setTarget(mh20);
            }
            acc += (int) customInv.invokeExact(i);
            acc += (int) ifaceMh.invokeExact(okOp, i);

            if ((i & 511) == 0) {
                try {
                    acc += (int) ifaceMh.invokeExact((PhaseOp) null, i);
                } catch (NullPointerException e) {
                    acc += 1;
                }
                try {
                    acc += (int) ifaceAsObj.invokeExact((Object) "not-a-PhaseOp", i);
                } catch (ClassCastException | IncompatibleClassChangeError e) {
                    acc += 2;
                }
            }
        }
        return acc;
    }

    // --- 5. Deterministic StackOverflowError + Custom Java ClassLoader defineClass ---
    public static long deepRecurse(long a, long b, long c, long d, long e, long f, long g, long h) {
        long x0 = a + 1, x1 = b + 2, x2 = c + 3, x3 = d + 4;
        long x4 = e + 5, x5 = f + 6, x6 = g + 7, x7 = h + 8;
        return deepRecurse(x0, x1, x2, x3, x4, x5, x6, x7) + x0;
    }

    public static class TinyLoaded {
        public static int compute(int x) { return x * 3 + 7; }
    }

    public static class ByteArrayLoader extends ClassLoader {
        public ByteArrayLoader() { super(null); }
        public Class<?> loadFromBytes(String name, byte[] bytes) {
            return defineClass(name, bytes, 0, bytes.length);
        }
    }

    public static int runStackOverflowAndCustomClassLoader() throws Exception {
        int acc = 0;
        try {
            acc += (int) deepRecurse(1, 2, 3, 4, 5, 6, 7, 8);
        } catch (StackOverflowError e) {
            acc += 100;
        }

        // Load TinyLoaded.class bytes into a fresh custom Java ClassLoader
        try (InputStream in = AdvancedVmSuite.class.getResourceAsStream("AdvancedVmSuite$TinyLoaded.class")) {
            byte[] bytes = in.readAllBytes();
            ByteArrayLoader loader = new ByteArrayLoader();
            Class<?> defined = loader.loadFromBytes("AdvancedVmSuite$TinyLoaded", bytes);
            Object res = defined.getMethod("compute", int.class).invoke(null, 10);
            acc += (Integer) res;
            if (defined.getClassLoader() == loader) {
                acc += 1;
            }
        }
        return acc;
    }
}
"#;

#[expect(
    clippy::too_many_lines,
    reason = "registers custom sync/async intrinsics and invokes phase-shift mega, monitors, and classloader suite"
)]
#[test]
fn jit_phase_shift_mega_nested_monitors_custom_intrinsics_and_classloader() -> Result<()> {
    let classes = compile_coverage_fixtures()?;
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
            .max_java_stack_size(64 * 1024)
            .add_sync_intrinsic(
                "AdvancedVmSuite.syncCompute(IJFDLjava/lang/String;)D",
                |_thread: Arc<Thread>, mut params: Parameters| {
                    let str_arg = params.pop()?;
                    let dbl_arg = params.pop_double()?;
                    let flt_arg = params.pop_float()?;
                    let long_arg = params.pop_long()?;
                    let int_arg = params.pop_int()?;
                    let bonus = if str_arg.is_null() { 0.0 } else { 1.0 };
                    #[expect(clippy::cast_precision_loss, reason = "test checksum")]
                    let out = f64::from(int_arg)
                        + (long_arg as f64)
                        + f64::from(flt_arg)
                        + dbl_arg
                        + bonus;
                    Ok(Some(Value::Double(out)))
                },
            )
            .add_sync_intrinsic(
                "AdvancedVmSuite.syncFloat(F)F",
                |_thread: Arc<Thread>, mut params: Parameters| {
                    let x = params.pop_float()?;
                    Ok(Some(Value::Float(x + 1.5)))
                },
            )
            .add_sync_intrinsic(
                "AdvancedVmSuite.syncLong(J)J",
                |_thread: Arc<Thread>, mut params: Parameters| {
                    let x = params.pop_long()?;
                    Ok(Some(Value::Long(x + 5)))
                },
            )
            .add_sync_intrinsic(
                "AdvancedVmSuite.syncObj(Ljava/lang/Object;)Ljava/lang/Object;",
                |_thread: Arc<Thread>, mut params: Parameters| {
                    let o = params.pop()?;
                    Ok(Some(o))
                },
            )
            .add_sync_intrinsic(
                "AdvancedVmSuite.syncVoid(I)V",
                |_thread: Arc<Thread>, mut params: Parameters| {
                    let _ = params.pop_int()?;
                    Ok(None)
                },
            )
            .add_sync_intrinsic(
                "AdvancedVmSuite.syncFail(I)I",
                |_thread: Arc<Thread>, mut params: Parameters| {
                    let x = params.pop_int()?;
                    Err(JavaError::IllegalArgumentException(format!("bad {x}")).into())
                },
            )
            .add_async_intrinsic(
                "AdvancedVmSuite.asyncCompute(II)I",
                |_thread: Arc<Thread>, mut params: Parameters| async move {
                    let b = params.pop_int()?;
                    let a = params.pop_int()?;
                    Ok(Some(Value::Int(a + b)))
                },
            )
            .build()?;
        let vm = VM::new(config).await?;
        assert!(vm.is_jit_enabled(), "JIT must be enabled");

        let phase = vm
            .try_invoke("AdvancedVmSuite", "runPhaseShiftMega()J", &[] as &[Value])
            .await?
            .as_i64()?;
        assert!(phase > 0);

        let locks = vm
            .try_invoke(
                "AdvancedVmSuite",
                "runNestedThinLocksAndInflation()I",
                &[] as &[Value],
            )
            .await?
            .as_i32()?;
        assert!(locks > 0);

        let intr = vm
            .try_invoke(
                "AdvancedVmSuite",
                "runCustomIntrinsicsAndMathFast(I)J",
                &[Value::Int(2_500)],
            )
            .await?
            .as_i64()?;
        assert_ne!(intr, 0);

        let fmh = vm
            .try_invoke(
                "AdvancedVmSuite",
                "runAllFieldMhAndCustomCallSite(I)J",
                &[Value::Int(2_000)],
            )
            .await?
            .as_i64()?;
        assert_ne!(fmh, 0);

        let so_cl = vm
            .try_invoke(
                "AdvancedVmSuite",
                "runStackOverflowAndCustomClassLoader()I",
                &[] as &[Value],
            )
            .await?
            .as_i32()?;
        assert_eq!(so_cl, 138); // 100 (SOE) + 37 (compute(10)) + 1 (loader check)
        Ok(())
    })
}

#[test]
fn cds_archive_dump_reload_invoke_main_and_non_daemon_threads() -> Result<()> {
    let classes = compile_coverage_fixtures()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let dir = tempfile::tempdir()?;
        let archive_path = dir.path().join("cov_test.rcds");

        // 1. Dump CDS archive + run static main(String[]), Java 25 instance main(), and wait for non-daemon thread + shutdown hook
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
                .main_class("AdvancedVmSuite")
                .class_data_archive(archive_path.clone())
                .share_mode(ShareMode::Dump)
                .interpreted(false)
                .build()?;
            let vm = VM::new(config).await?;
            assert!(vm.is_standard_cds_dumpable());
            let _ = vm.default_class_data_archive_path();

            let _ = vm.invoke_main(&["one", "two"]).await?;
            // Java 25 instance void main() entry point
            let _ = vm.invoke_class_main("InstanceMain", &[] as &[&str]).await?;
            // Error path: class without main method
            assert!(
                vm.invoke_class_main("java/lang/Object", &[] as &[&str])
                    .await
                    .is_err()
            );

            let stats = vm.dump_class_data_archive(&archive_path).await?;
            assert!(stats.classes > 0);
            assert!(archive_path.is_file());

            // Waits for non-daemon worker thread, runs shutdown hook, aborts daemon thread
            vm.wait_for_non_daemon_threads().await?;
        }

        // 2. Boot a second VM with ShareMode::On from the freshly dumped CDS archive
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
                .class_data_archive(archive_path.clone())
                .share_mode(ShareMode::On)
                .interpreted(false)
                .build()?;
            let vm = VM::new(config).await?;
            assert!(vm.is_cds_archive_active());
            let pong = vm
                .try_invoke("AdvancedVmSuite", "ping()I", &[] as &[Value])
                .await?
                .as_i32()?;
            assert_eq!(pong, 42);
        }

        // 3. Boot a third VM with ShareMode::Auto (hits already-seeded IMAGE_CACHE path)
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
                .class_data_archive(archive_path)
                .share_mode(ShareMode::Auto)
                .interpreted(true)
                .build()?;
            let vm = VM::new(config).await?;
            let pong = vm
                .try_invoke("AdvancedVmSuite", "ping()I", &[] as &[Value])
                .await?
                .as_i32()?;
            assert_eq!(pong, 42);
        }
        Ok(())
    })
}
