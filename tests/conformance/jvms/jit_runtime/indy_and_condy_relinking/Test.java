import java.lang.invoke.CallSite;
import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;
import java.lang.invoke.MutableCallSite;
import java.lang.invoke.SwitchPoint;
import java.lang.invoke.VolatileCallSite;
import support.ClassBuilder;
import support.MemoryLoader;

/**
 * Verifies JIT handling of invokedynamic CallSite relinking (MutableCallSite, VolatileCallSite,
 * SwitchPoint invalidation) and CONSTANT_Dynamic (condy) bootstrap caching under hot loops.
 */
public class Test {
    public static MutableCallSite MUTABLE_SITE;
    public static VolatileCallSite VOLATILE_SITE;
    public static SwitchPoint SWITCH_POINT;
    public static int CONDY_INT_CALLS = 0;
    public static int CONDY_STR_CALLS = 0;
    public static int CONDY_NULL_CALLS = 0;

    public static int targetAdd(int x) { return x + 10; }
    public static int targetMul(int x) { return x * 3; }
    public static int targetSub(int x) { return x - 7; }
    public static int targetThrow(int x) { throw new IllegalStateException("relink-err:" + x); }

    public static CallSite bsmMutable(MethodHandles.Lookup lookup, String name, MethodType type) throws Throwable {
        MethodHandle initial = lookup.findStatic(Test.class, "targetAdd", type);
        MUTABLE_SITE = new MutableCallSite(initial);
        return MUTABLE_SITE;
    }

    public static CallSite bsmVolatile(MethodHandles.Lookup lookup, String name, MethodType type) throws Throwable {
        MethodHandle initial = lookup.findStatic(Test.class, "targetAdd", type);
        VOLATILE_SITE = new VolatileCallSite(initial);
        return VOLATILE_SITE;
    }

    public static CallSite bsmSwitchPoint(MethodHandles.Lookup lookup, String name, MethodType type) throws Throwable {
        MethodHandle fast = lookup.findStatic(Test.class, "targetAdd", type);
        MethodHandle fallback = lookup.findStatic(Test.class, "targetMul", type);
        SWITCH_POINT = new SwitchPoint();
        return new MutableCallSite(SWITCH_POINT.guardWithTest(fast, fallback));
    }

    public static int bsmCondyInt(MethodHandles.Lookup lookup, String name, Class<?> type) {
        CONDY_INT_CALLS++;
        return 12345;
    }

    public static String bsmCondyStr(MethodHandles.Lookup lookup, String name, Class<?> type) {
        CONDY_STR_CALLS++;
        return "condy-cached-value";
    }

    public static Object bsmCondyNull(MethodHandles.Lookup lookup, String name, Class<?> type) {
        CONDY_NULL_CALLS++;
        return null;
    }

    private static Class<?> buildInvokerClass() throws Exception {
        ClassBuilder cb = ClassBuilder.of("IndyCondyHarness").majorVersion(55).withDefaultConstructor();
        ClassBuilder.ConstantPool cp = cb.cp();

        int mhMut = cp.methodHandle(ClassBuilder.REF_invokeStatic,
                cp.methodRef("Test", "bsmMutable",
                        "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;"));
        int mhVol = cp.methodHandle(ClassBuilder.REF_invokeStatic,
                cp.methodRef("Test", "bsmVolatile",
                        "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;"));
        int mhSp = cp.methodHandle(ClassBuilder.REF_invokeStatic,
                cp.methodRef("Test", "bsmSwitchPoint",
                        "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;"));
        int mhCondyInt = cp.methodHandle(ClassBuilder.REF_invokeStatic,
                cp.methodRef("Test", "bsmCondyInt",
                        "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/Class;)I"));
        int mhCondyStr = cp.methodHandle(ClassBuilder.REF_invokeStatic,
                cp.methodRef("Test", "bsmCondyStr",
                        "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/String;"));
        int mhCondyNull = cp.methodHandle(ClassBuilder.REF_invokeStatic,
                cp.methodRef("Test", "bsmCondyNull",
                        "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/Object;"));

        int bsmMutIdx = cb.addBootstrapMethod(mhMut);
        int bsmVolIdx = cb.addBootstrapMethod(mhVol);
        int bsmSpIdx = cb.addBootstrapMethod(mhSp);
        int bsmCondyIntIdx = cb.addBootstrapMethod(mhCondyInt);
        int bsmCondyStrIdx = cb.addBootstrapMethod(mhCondyStr);
        int bsmCondyNullIdx = cb.addBootstrapMethod(mhCondyNull);

        int indyMut = cp.invokeDynamic(bsmMutIdx, "callMut", "(I)I");
        int indyVol = cp.invokeDynamic(bsmVolIdx, "callVol", "(I)I");
        int indySp = cp.invokeDynamic(bsmSpIdx, "callSp", "(I)I");
        int condyInt = cp.dynamic(bsmCondyIntIdx, "cInt", "I");
        int condyStr = cp.dynamic(bsmCondyStrIdx, "cStr", "Ljava/lang/String;");
        int condyNull = cp.dynamic(bsmCondyNullIdx, "cNull", "Ljava/lang/Object;");

        cb.withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "callMut", "(I)I", 2, 1, c -> c
                .iload(0)
                .invokedynamic(indyMut)
                .ireturn());
        cb.withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "callVol", "(I)I", 2, 1, c -> c
                .iload(0)
                .invokedynamic(indyVol)
                .ireturn());
        cb.withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "callSp", "(I)I", 2, 1, c -> c
                .iload(0)
                .invokedynamic(indySp)
                .ireturn());
        cb.withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "loadCondyInt", "()I", 2, 0, c -> c
                .ldc(condyInt)
                .ireturn());
        cb.withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "loadCondyStr", "()Ljava/lang/String;", 2, 0, c -> c
                .ldc(condyStr)
                .areturn());
        cb.withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "loadCondyNull", "()Ljava/lang/Object;", 2, 0, c -> c
                .ldc(condyNull)
                .areturn());

        MemoryLoader loader = new MemoryLoader(Test.class.getClassLoader());
        return loader.define("IndyCondyHarness", cb.build());
    }

    public static void main(String[] args) throws Throwable {
        Class<?> harness = buildInvokerClass();
        MethodHandles.Lookup lookup = MethodHandles.lookup();
        MethodType i2i = MethodType.methodType(int.class, int.class);
        MethodHandle callMut = lookup.findStatic(harness, "callMut", i2i);
        MethodHandle callVol = lookup.findStatic(harness, "callVol", i2i);
        MethodHandle callSp = lookup.findStatic(harness, "callSp", i2i);
        MethodHandle loadInt = lookup.findStatic(harness, "loadCondyInt", MethodType.methodType(int.class));
        MethodHandle loadStr = lookup.findStatic(harness, "loadCondyStr", MethodType.methodType(String.class));
        MethodHandle loadNull = lookup.findStatic(harness, "loadCondyNull", MethodType.methodType(Object.class));

        // Phase 1: Warm up all invokedynamic and condy call sites in hot JIT loops.
        long mut1 = 0, vol1 = 0, sp1 = 0, ciSum = 0;
        for (int i = 0; i < 8000; i++) {
            mut1 += (int) callMut.invokeExact(i & 31);
            vol1 += (int) callVol.invokeExact(i & 31);
            sp1 += (int) callSp.invokeExact(i & 31);
            ciSum += (int) loadInt.invokeExact();
            String s = (String) loadStr.invokeExact();
            if (!"condy-cached-value".equals(s)) {
                throw new AssertionError("condy string mismatch: " + s);
            }
            Object n = loadNull.invokeExact();
            if (n != null) {
                throw new AssertionError("condy null mismatch: " + n);
            }
        }

        // Phase 2: Relink MutableCallSite, VolatileCallSite, and invalidate SwitchPoint.
        MUTABLE_SITE.setTarget(lookup.findStatic(Test.class, "targetMul", i2i));
        MutableCallSite.syncAll(new MutableCallSite[] { MUTABLE_SITE });
        VOLATILE_SITE.setTarget(lookup.findStatic(Test.class, "targetSub", i2i));
        SwitchPoint.invalidateAll(new SwitchPoint[] { SWITCH_POINT });

        long mut2 = 0, vol2 = 0, sp2 = 0;
        for (int i = 0; i < 8000; i++) {
            mut2 += (int) callMut.invokeExact(i & 31);
            vol2 += (int) callVol.invokeExact(i & 31);
            sp2 += (int) callSp.invokeExact(i & 31);
        }

        // Phase 3: Relink MutableCallSite to a throwing target, catch, then relink again.
        MUTABLE_SITE.setTarget(lookup.findStatic(Test.class, "targetThrow", i2i));
        MutableCallSite.syncAll(new MutableCallSite[] { MUTABLE_SITE });
        int thrown = 0;
        for (int i = 0; i < 50; i++) {
            try {
                int ignored = (int) callMut.invokeExact(i);
                throw new AssertionError("expected exception, got " + ignored);
            } catch (IllegalStateException e) {
                thrown++;
            }
        }
        MUTABLE_SITE.setTarget(lookup.findStatic(Test.class, "targetSub", i2i));
        MutableCallSite.syncAll(new MutableCallSite[] { MUTABLE_SITE });
        long mut3 = 0;
        for (int i = 0; i < 4000; i++) {
            mut3 += (int) callMut.invokeExact(i & 31);
        }

        System.out.println("MUT:" + mut1 + "," + mut2 + "," + mut3 + " THROWN:" + thrown);
        System.out.println("VOL:" + vol1 + "," + vol2 + " SP:" + sp1 + "," + sp2);
        System.out.println("CONDY:" + ciSum + " BSM:" + CONDY_INT_CALLS + "," + CONDY_STR_CALLS + "," + CONDY_NULL_CALLS);
    }
}
