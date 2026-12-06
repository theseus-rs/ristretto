import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;
import java.lang.reflect.Method;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    private static final AtomicInteger INVOCATIONS = new AtomicInteger(0);

    public static void exitWithArgs(String[] values) {
        int count = INVOCATIONS.incrementAndGet();
        System.out.println("TARGET:" + count + ":" + (values == null ? "null" : values.length));
        if (count != 1) {
            System.out.println("ERROR:reinvoked");
            Runtime.getRuntime().halt(99);
        }
        System.exit(42);
    }

    public static void exitWithMessage(String tag, int code) {
        int count = INVOCATIONS.incrementAndGet();
        System.out.println("BMH:" + count + ":" + tag);
        if (count != 1) {
            System.out.println("ERROR:reinvoked");
            Runtime.getRuntime().halt(99);
        }
        System.exit(code);
    }

    public static final class ExitingCtor {
        public ExitingCtor(String label) {
            int count = INVOCATIONS.incrementAndGet();
            System.out.println("CTOR:" + count + ":" + label);
            if (count != 1) {
                System.out.println("ERROR:reinvoked");
                Runtime.getRuntime().halt(99);
            }
            System.exit(42);
        }
    }

    public static void main(String[] args) throws Throwable {
        String mode = args.length > 0 ? args[0] : "method_invoke";
        Runtime.getRuntime().addShutdownHook(new Thread(() ->
            System.out.println("HOOK:" + mode + ":" + INVOCATIONS.get())
        ));

        MethodHandles.Lookup lookup = MethodHandles.lookup();
        switch (mode) {
            case "method_invoke": {
                Method method = Test.class.getMethod("exitWithArgs", String[].class);
                method.invoke(null, (Object) new String[]{"a", "b"});
                break;
            }
            case "mh_invoke_exact": {
                MethodHandle mh = lookup.findStatic(
                    Test.class,
                    "exitWithArgs",
                    MethodType.methodType(void.class, String[].class)
                );
                mh.invokeExact(new String[]{"x"});
                break;
            }
            case "bmh_insert_args": {
                MethodHandle mh = lookup.findStatic(
                    Test.class,
                    "exitWithMessage",
                    MethodType.methodType(void.class, String.class, int.class)
                );
                MethodHandle bound = MethodHandles.insertArguments(mh, 0, "bound");
                bound.invokeExact(42);
                break;
            }
            case "constructor_exit": {
                MethodHandle ctor = lookup.findConstructor(
                    ExitingCtor.class,
                    MethodType.methodType(void.class, String.class)
                );
                ExitingCtor ignored = (ExitingCtor) ctor.invokeExact("init");
                System.out.println("UNREACHABLE:" + ignored);
                break;
            }
            default:
                throw new IllegalArgumentException("Unknown mode: " + mode);
        }
        System.out.println("UNREACHABLE");
    }
}
