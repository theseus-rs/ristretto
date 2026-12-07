import java.lang.reflect.Method;
import java.util.List;
import java.util.function.Supplier;
import java.util.stream.Collectors;

public class Test {
    static final class Callee {
        static Class<?> caller() {
            return StackWalker.getInstance(StackWalker.Option.RETAIN_CLASS_REFERENCE).getCallerClass();
        }
    }

    static final class DirectCaller {
        static Class<?> invokeCallee() {
            return Callee.caller();
        }
    }

    public static void main(String[] args) throws Exception {
        Class<?> observed = DirectCaller.invokeCallee();
        System.out.println("CALLER:" + observed.getName());

        Supplier<List<String>> walkHidden = () -> StackWalker.getInstance(StackWalker.Option.SHOW_HIDDEN_FRAMES)
                .walk(s -> s.map(StackWalker.StackFrame::getClassName).collect(Collectors.toList()));

        List<String> hidFrames = walkHidden.get();
        boolean hidHasLambda = hidFrames.stream().anyMatch(n -> n.contains("$$Lambda"));
        System.out.println("HID_HAS_LAMBDA:" + hidHasLambda);

        Method m = DirectCaller.class.getDeclaredMethod("invokeCallee");
        Class<?> viaReflect = (Class<?>) m.invoke(null);
        System.out.println("REFLECT_CALLER:" + viaReflect.getName());
    }
}
