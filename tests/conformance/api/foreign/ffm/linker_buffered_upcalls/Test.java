import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;
import jdk.incubator.foreign.CLinker;
import jdk.incubator.foreign.FunctionDescriptor;
import jdk.incubator.foreign.MemoryAddress;
import jdk.incubator.foreign.ResourceScope;
import support.Checks;

public class Test {
    public static double combine(long a, double b, int c, float d) {
        return a + 2 * b + 3 * c + 4 * d;
    }

    public static long difference(long a, long b) {
        return a - b;
    }

    public static long weighted(long a, long b, long c, long d, long e, long f, long g, long h, long i) {
        return a + 2 * b + 3 * c + 4 * d + 5 * e + 6 * f + 7 * g + 8 * h + 9 * i;
    }

    public static void main(String[] args) throws Throwable {
        CLinker linker = CLinker.getInstance();
        try (ResourceScope scope = ResourceScope.newConfinedScope()) {
            MethodType mixed = MethodType.methodType(double.class, long.class, double.class, int.class, float.class);
            FunctionDescriptor layout = FunctionDescriptor.of(CLinker.C_DOUBLE,
                    CLinker.C_LONG_LONG, CLinker.C_DOUBLE, CLinker.C_INT, CLinker.C_FLOAT);
            MethodHandle target = MethodHandles.lookup().findStatic(Test.class, "combine", mixed);
            MemoryAddress callback = linker.upcallStub(target, layout, scope);
            MethodHandle call = linker.downcallHandle(callback, mixed, layout);
            double result = (double) call.invokeExact(123L, -17.25, -9, 0.125f);
            Checks.assertEquals(Double.doubleToLongBits(62.0), Double.doubleToLongBits(result),
                    "mixed arguments and floating-point return");

            MethodType ints = MethodType.methodType(long.class, long.class, long.class);
            layout = FunctionDescriptor.of(CLinker.C_LONG_LONG, CLinker.C_LONG_LONG, CLinker.C_LONG_LONG);
            target = MethodHandles.lookup().findStatic(Test.class, "difference", ints);
            callback = linker.upcallStub(target, layout, scope);
            call = linker.downcallHandle(callback, ints, layout);
            long value = (long) call.invokeExact(0x100000002L, 9L);
            Checks.assertEquals(0xfffffff9L, value, "full-width integral return");

            MethodType wide = MethodType.methodType(long.class, long.class, long.class, long.class, long.class,
                    long.class, long.class, long.class, long.class, long.class);
            layout = FunctionDescriptor.of(CLinker.C_LONG_LONG, CLinker.C_LONG_LONG, CLinker.C_LONG_LONG,
                    CLinker.C_LONG_LONG, CLinker.C_LONG_LONG, CLinker.C_LONG_LONG, CLinker.C_LONG_LONG,
                    CLinker.C_LONG_LONG, CLinker.C_LONG_LONG, CLinker.C_LONG_LONG);
            target = MethodHandles.lookup().findStatic(Test.class, "weighted", wide);
            callback = linker.upcallStub(target, layout, scope);
            call = linker.downcallHandle(callback, wide, layout);
            value = (long) call.invokeExact(1L, 2L, 3L, 4L, 5L, 6L, 7L, 8L, 9L);
            Checks.assertEquals(285L, value, "arguments passed in registers and on the stack");
        }
        System.out.println("buffered callbacks passed");
    }
}
