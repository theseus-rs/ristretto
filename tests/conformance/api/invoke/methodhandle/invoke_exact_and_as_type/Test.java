import java.lang.invoke.*;
public class Test {
    public static long widen(long x) { return x + 1L; }
    public static void main(String[] args) throws Throwable {
        MethodHandle mh = MethodHandles.lookup().findStatic(Test.class, "widen", MethodType.methodType(long.class, long.class));
        try {
            long r = (long) mh.invokeExact(5); // int != long -> WMTE
            throw new AssertionError("expected WMTE, got " + r);
        } catch (WrongMethodTypeException expected) {}
        Object res = mh.invoke(Integer.valueOf(5));
        if (!Long.valueOf(6L).equals(res)) throw new AssertionError("invoke adapt: " + res);
        MethodHandle adapted = mh.asType(MethodType.methodType(Long.class, int.class));
        if (!Long.valueOf(10L).equals((Long) adapted.invokeExact(9))) throw new AssertionError("asType");
        System.out.println("API.INVOKE.INVOKE_EXACT_AND_AS_TYPE passed");
    }
}
