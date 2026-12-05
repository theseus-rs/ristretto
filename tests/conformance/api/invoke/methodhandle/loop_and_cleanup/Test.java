import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;
import java.util.Arrays;
import java.util.Collections;

public class Test {
    private static final StringBuilder cleanups = new StringBuilder();

    static long appendDigit(long value, int index) {
        return value * 10 + index;
    }

    static long addLength(long value, String element) {
        return value + element.length();
    }

    static long parse(String value) {
        return Long.parseLong(value);
    }

    static long cleanup(Throwable thrown, long result, String input) {
        if (thrown != null && result != 0L) throw new AssertionError("default long");
        cleanups.append(input).append('=');
        cleanups.append(thrown == null ? "ok" : thrown.getClass().getSimpleName()).append(';');
        return result + 1;
    }

    static String reference(String value) {
        if (value == null) throw new IllegalArgumentException("target");
        return value;
    }

    static String cleanupReference(Throwable thrown, String result) {
        if (thrown == null) return result.toUpperCase(java.util.Locale.ROOT);
        if (result != null) throw new AssertionError("default reference");
        throw new IllegalStateException("cleanup", thrown);
    }

    static void cleanupVoid(Throwable thrown) {
        if (!(thrown instanceof UnsupportedOperationException)) throw new AssertionError(thrown);
        cleanups.append("void;");
    }

    static MethodHandle method(String name, Class<?> result, Class<?>... args) throws Exception {
        return MethodHandles.lookup().findStatic(Test.class, name, MethodType.methodType(result, args));
    }

    public static void main(String[] args) throws Throwable {
        MethodHandle times = MethodHandles.countedLoop(
            MethodHandles.constant(int.class, 4), MethodHandles.zero(long.class),
            method("appendDigit", long.class, long.class, int.class));
        if ((long) times.invokeExact() != 123L) throw new AssertionError("counter or accumulator");

        MethodHandle sum = MethodHandles.iteratedLoop(
            null, MethodHandles.constant(long.class, 3L),
            method("addLength", long.class, long.class, String.class));
        if ((long) sum.invokeExact((Iterable<?>) Collections.emptyList()) != 3L
            || (long) sum.invokeExact((Iterable<?>) Arrays.asList("abcd", "ef")) != 9L) {
            throw new AssertionError("iterated loop");
        }

        MethodHandle guarded = MethodHandles.tryFinally(
            method("parse", long.class, String.class),
            method("cleanup", long.class, Throwable.class, long.class, String.class));
        if ((long) guarded.invokeExact("41") != 42L) throw new AssertionError("cleanup result");
        try {
            long result = (long) guarded.invokeExact("bad");
            throw new AssertionError("invalid input returned " + result);
        } catch (NumberFormatException expected) {
            if (!cleanups.toString().equals("41=ok;bad=NumberFormatException;")) {
                throw new AssertionError(cleanups);
            }
        }
        MethodHandle reference = MethodHandles.tryFinally(
            method("reference", String.class, String.class),
            method("cleanupReference", String.class, Throwable.class, String.class));
        if (!"OK".equals((String) reference.invokeExact("ok"))) throw new AssertionError("cleanup transforms return");
        try {
            String result = (String) reference.invokeExact((String) null);
            throw new AssertionError(result);
        } catch (IllegalStateException replacement) {
            if (!(replacement.getCause() instanceof IllegalArgumentException)) throw new AssertionError(replacement);
        }

        UnsupportedOperationException signal = new UnsupportedOperationException();
        MethodHandle voidTarget = MethodHandles.throwException(void.class, UnsupportedOperationException.class);
        MethodHandle voidGuard = MethodHandles.tryFinally(voidTarget, method("cleanupVoid", void.class, Throwable.class));
        try {
            voidGuard.invokeExact(signal);
            throw new AssertionError("void target returned");
        } catch (UnsupportedOperationException expected) {
            if (expected != signal || !cleanups.toString().endsWith("void;")) throw new AssertionError(expected);
        }
        System.out.println("loop and cleanup passed");
    }
}
