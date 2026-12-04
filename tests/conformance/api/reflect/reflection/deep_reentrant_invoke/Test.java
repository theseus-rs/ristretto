import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;
import java.lang.reflect.Method;

public class Test {
    private static Method reflectStep;
    private static MethodHandle handleStep;

    public static int stepReflect(int remaining) throws Throwable {
        if (remaining <= 0) {
            return 0;
        }
        Integer next = Integer.class.cast(handleStep.invokeWithArguments(remaining - 1));
        return next.intValue() + 1;
    }

    public static int stepHandle(int remaining) throws Throwable {
        if (remaining <= 0) {
            return 0;
        }
        Integer next = Integer.class.cast(reflectStep.invoke(null, remaining - 1));
        return next.intValue() + 1;
    }

    public static void main(String[] args) throws Throwable {
        reflectStep = Test.class.getMethod("stepReflect", int.class);
        handleStep = MethodHandles.lookup().findStatic(
                Test.class,
                "stepHandle",
                MethodType.methodType(int.class, int.class));

        int depth = 128;
        int result = stepReflect(depth);
        if (result != depth) {
            throw new AssertionError("expected " + depth + ", got " + result);
        }
        System.out.println("API.REFLECT.DEEP_REENTRANT_INVOKE passed");
    }
}
