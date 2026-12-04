import java.util.function.*;
import support.Checks;

public class Test {
    static int evalCount = 0;

    static String receiver(String val) {
        evalCount++;
        return val;
    }

    public static void main(String[] args) {
        evalCount = 0;
        Supplier<Integer> len = receiver("hello")::length;
        Checks.assertEquals(evalCount, 1, "receiver evaluated eagerly at method-ref creation");
        Checks.assertEquals(len.get().intValue(), 5, "invoked 1");
        Checks.assertEquals(len.get().intValue(), 5, "invoked 2");
        Checks.assertEquals(evalCount, 1, "receiver NOT re-evaluated on invocation");

        // JLS 15.13.3: null receiver expression throws NPE immediately at method-ref evaluation!
        Checks.assertThrows(NullPointerException.class, () -> {
            Supplier<Integer> bad = receiver(null)::length;
            if (bad == null) throw new AssertionError();
        }, "null bound method-ref must throw NPE at creation");

        // Array constructor references (1D and 2D)
        IntFunction<int[]> intArrMaker = int[]::new;
        int[] a = intArrMaker.apply(5);
        Checks.assertEquals(a.length, 5, "int[]::new");

        IntFunction<String[][]> matMaker = String[][]::new;
        String[][] m = matMaker.apply(3);
        Checks.assertEquals(m.length, 3, "String[][]::new");
        Checks.assertEquals(m.getClass(), String[][].class, "exact 2D array class");

        // Unbound instance method reference
        BiFunction<String, Integer, Character> charAt = String::charAt;
        Checks.assertEquals(charAt.apply("abcd", 2), Character.valueOf('c'), "unbound String::charAt");

        System.out.println("JLS.15.13.METHOD_REF_EVAL_AND_NPE passed");
    }
}
