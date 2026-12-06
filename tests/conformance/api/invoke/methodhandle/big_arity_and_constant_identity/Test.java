import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;

public class Test {
    static long sumMany(
            int a1, long a2, int a3, double a4, int a5, long a6, int a7, int a8,
            int a9, long a10, int a11, double a12, int a13, long a14, int a15, String tag) {
        return a1 + a2 + a3 + (long) a4 + a5 + a6 + a7 + a8
                + a9 + a10 + a11 + (long) a12 + a13 + a14 + a15 + tag.length();
    }

    public static void main(String[] args) throws Throwable {
        MethodHandle cInt = MethodHandles.constant(int.class, 42);
        MethodHandle idStr = MethodHandles.identity(String.class);
        MethodHandle zLong = MethodHandles.zero(long.class);
        MethodHandle emptyVoid = MethodHandles.empty(MethodType.methodType(void.class, int.class, String.class));

        System.out.println("CONST:" + (int) cInt.invokeExact());
        System.out.println("ID:" + (String) idStr.invokeExact("abc"));
        System.out.println("ZERO:" + (long) zLong.invokeExact());
        emptyVoid.invokeExact(1, "ignored");

        MethodHandle dropped = MethodHandles.dropArguments(idStr, 0, int.class, double.class);
        System.out.println("DROP:" + (String) dropped.invokeExact(99, 1.5, "kept"));

        MethodType bigMt = MethodType.methodType(long.class,
                int.class, long.class, int.class, double.class, int.class, long.class, int.class, int.class,
                int.class, long.class, int.class, double.class, int.class, long.class, int.class, String.class);
        MethodHandle big = MethodHandles.lookup().findStatic(Test.class, "sumMany", bigMt);
        long r = (long) big.invokeExact(1, 2L, 3, 4.0, 5, 6L, 7, 8, 9, 10L, 11, 12.0, 13, 14L, 15, "hello");
        System.out.println("BIG_ARITY:" + r);

        MethodHandle bound = MethodHandles.insertArguments(big, 0, 1, 2L, 3, 4.0);
        long r2 = (long) bound.invokeExact(5, 6L, 7, 8, 9, 10L, 11, 12.0, 13, 14L, 15, "hi");
        System.out.println("BIG_BOUND:" + r2);
    }
}
