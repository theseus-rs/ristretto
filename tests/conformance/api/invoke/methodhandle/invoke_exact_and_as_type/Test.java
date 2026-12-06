import java.lang.invoke.*;
public class Test {
    public static long widen(long x) { return x + 1L; }
    private static void checkPrimitiveAdapters() throws Throwable {
        Class<?>[] types = {boolean.class, byte.class, short.class, char.class, int.class,
                            long.class, float.class, double.class};
        Object[] values = {true, (byte) -103, (short) -8193, '\uffee', 0x12345678,
                           9007199254740993L, -0.0f, Double.NaN};
        Object[] zeros = {false, (byte) 0, (short) 0, (char) 0, 0, 0L, 0.0f, 0.0d};
        MethodType boxed = MethodType.methodType(Object.class, Object.class);
        for (int i = 0; i < types.length; i++) {
            MethodHandle identity = MethodHandles.identity(types[i]);
            MethodHandle adapter = identity.asType(boxed);
            Object value = values[i];
            if (!value.equals((Object) adapter.invokeExact(value))) throw new AssertionError("identity " + types[i]);
            MethodHandle spread = identity.asSpreader(Object[].class, 1)
                    .asType(MethodType.methodType(Object.class, Object[].class));
            if (!value.equals((Object) spread.invokeExact(new Object[] {value}))) throw new AssertionError("spread " + types[i]);
            try {
                Object unused = adapter.invokeExact((Object) null);
                throw new AssertionError("unboxed null as " + unused);
            } catch (NullPointerException expected) {}
            MethodHandle explicit = MethodHandles.explicitCastArguments(identity,
                    MethodType.methodType(types[i], Object.class)).asType(boxed);
            if (!zeros[i].equals((Object) explicit.invokeExact((Object) null))) throw new AssertionError("default " + types[i]);
        }
        MethodHandle flag = MethodHandles.explicitCastArguments(MethodHandles.identity(boolean.class),
                MethodType.methodType(boolean.class, int.class));
        if (!(boolean) flag.invokeExact(-3) || (boolean) flag.invokeExact(254)) throw new AssertionError("boolean low bit");
    }

    public static void main(String[] args) throws Throwable {
        checkPrimitiveAdapters();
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
