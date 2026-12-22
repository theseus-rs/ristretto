import java.io.Serializable;
import java.util.function.*;

public class Test {
    final String prefix;
    Test(String prefix) { this.prefix = prefix; }

    static String upper(String s) { return s.toUpperCase(); }
    String format(String s) { return prefix + s; }

    public static void main(String[] args) {
        // 1. Static method ref
        UnaryOperator<String> staticRef = Test::upper;
        // 2. Bound instance method ref
        Test t = new Test("pre:");
        UnaryOperator<String> boundRef = t::format;
        // 3. Unbound instance method ref
        ToIntFunction<String> unboundRef = String::length;
        // 4. Constructor ref
        Function<String, Test> ctorRef = Test::new;
        // 5. Array constructor ref
        IntFunction<String[]> arrRef = String[]::new;
        // Intersection cast serializable lambda
        Runnable ser = (Runnable & Serializable) () -> System.out.println("ser-lambda");
        ser.run();
        System.out.println(staticRef.apply("ab") + "|" + boundRef.apply("cd")
            + "|" + unboundRef.applyAsInt("hello")
            + "|" + ctorRef.apply("new:").format("ok")
            + "|" + arrRef.apply(3).length
            + "|" + (ser instanceof Serializable));
    }
}
