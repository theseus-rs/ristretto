import java.lang.invoke.MethodHandles;
import java.util.concurrent.atomic.AtomicInteger;
import support.*;

public class Test {
    public static final AtomicInteger bsmCalls = new AtomicInteger();

    public static int bsmInt(MethodHandles.Lookup lookup, String name, Class<?> type, int arg) {
        bsmCalls.incrementAndGet();
        return arg * 10 + name.length();
    }

    public static long bsmLong(MethodHandles.Lookup lookup, String name, Class<?> type, long arg) {
        bsmCalls.incrementAndGet();
        return arg ^ 0x123456789ABCDEF0L;
    }

    public static String bsmNull(MethodHandles.Lookup lookup, String name, Class<?> type) {
        bsmCalls.incrementAndGet();
        return null;
    }

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("CondyBasic").majorVersion(55).withDefaultConstructor();
        ClassBuilder.ConstantPool cp = cb.cp();

        int intBsmRef = cp.methodRef("Test", "bsmInt", "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/Class;I)I");
        int intBsmMh = cp.methodHandle(ClassBuilder.REF_invokeStatic, intBsmRef);
        int intBsmIdx = cb.addBootstrapMethod(intBsmMh, cp.integer(42));
        int dynInt = cp.dynamic(intBsmIdx, "hello", "I");

        int longBsmRef = cp.methodRef("Test", "bsmLong", "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/Class;J)J");
        int longBsmMh = cp.methodHandle(ClassBuilder.REF_invokeStatic, longBsmRef);
        int longBsmIdx = cb.addBootstrapMethod(longBsmMh, cp.longVal(0x0000FFFF0000FFFFL));
        int dynLong = cp.dynamic(longBsmIdx, "wide", "J");

        int nullBsmRef = cp.methodRef("Test", "bsmNull", "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/String;");
        int nullBsmMh = cp.methodHandle(ClassBuilder.REF_invokeStatic, nullBsmRef);
        int nullBsmIdx = cb.addBootstrapMethod(nullBsmMh);
        int dynNull = cp.dynamic(nullBsmIdx, "nil", "Ljava/lang/String;");

        int flags = ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC;
        cb.withMethod(flags, "getInt", "()I", 2, 0, c -> c.ldc(dynInt).ireturn());
        cb.withMethod(flags, "getLong", "()J", 2, 0, c -> c.ldc2w(dynLong).lreturn());
        cb.withMethod(flags, "getNull", "()Ljava/lang/String;", 2, 0, c -> c.ldc(dynNull).areturn());

        Class<?> cls = new MemoryLoader().define("CondyBasic", cb.build());
        int i1 = (Integer) cls.getMethod("getInt").invoke(null);
        int i2 = (Integer) cls.getMethod("getInt").invoke(null);
        Checks.assertEquals(i1, 425, "condy int");
        Checks.assertEquals(i2, 425, "condy int cached");
        Checks.assertEquals(bsmCalls.get(), 1, "condy int BSM called exactly once");

        long l1 = (Long) cls.getMethod("getLong").invoke(null);
        long l2 = (Long) cls.getMethod("getLong").invoke(null);
        long expectedLong = 0x0000FFFF0000FFFFL ^ 0x123456789ABCDEF0L;
        Checks.assertEquals(l1, expectedLong, "condy long");
        Checks.assertEquals(l2, expectedLong, "condy long cached");
        Checks.assertEquals(bsmCalls.get(), 2, "condy long BSM called exactly once");

        Object n1 = cls.getMethod("getNull").invoke(null);
        Object n2 = cls.getMethod("getNull").invoke(null);
        Checks.assertTrue(n1 == null, "condy null first");
        Checks.assertTrue(n2 == null, "condy null cached");
        Checks.assertEquals(bsmCalls.get(), 3, "condy null BSM called exactly once");

        System.out.println("JVMS.5.4.3.6.CONDY_BASIC passed");
    }
}
