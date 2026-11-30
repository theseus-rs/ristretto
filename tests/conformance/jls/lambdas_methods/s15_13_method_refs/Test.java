import java.util.function.*;
public class Test {
    static int dbl(int x) { return x * 2; }
    static class Box { final String s; Box(String s) { this.s = s; } }
    public static void main(String[] args) {
        IntUnaryOperator st = Test::dbl;
        String prefix = "hi:";
        Function<String, String> bound = prefix::concat;
        Function<String, Integer> unbound = String::length;
        Function<String, Box> ctor = Box::new;
        IntFunction<String[]> arr = String[]::new;
        if (st.applyAsInt(5) != 10 || !"hi:x".equals(bound.apply("x")) || unbound.apply("abcd") != 4
                || !"ok".equals(ctor.apply("ok").s) || arr.apply(3).length != 3) {
            throw new AssertionError("method refs");
        }
        System.out.println("JLS.15.13.METHOD_REFS passed");
    }
}
