import support.Checks;

public class Test {
    static final StringBuilder log = new StringBuilder();

    static int id(String tag, int v) {
        log.append(tag);
        return v;
    }

    static int boom(String tag) {
        log.append(tag);
        throw new IllegalStateException(tag);
    }

    static int[] arr(String tag, int[] a) {
        log.append(tag);
        return a;
    }

    static int sum3(int a, int b, int c) {
        log.append("call");
        return a + b + c;
    }

    public static void main(String[] args) {
        log.setLength(0);
        int r = id("a", 1) + id("b", 2) * id("c", 3) + id("d", 4);
        Checks.assertEquals(r, 11, "binary expr result");
        Checks.assertEquals(log.toString(), "abcd", "strict left-to-right binary eval");

        log.setLength(0);
        try {
            int x = id("L", 10) / boom("R");
            throw new AssertionError("unreachable " + x);
        } catch (IllegalStateException expected) {
        }
        Checks.assertEquals(log.toString(), "LR", "LHS evaluated before RHS throws");

        // Array LHS evaluated before index, both before RHS; null target checked on assignment after index & RHS!
        log.setLength(0);
        try {
            arr("A", null)[id("I", 0)] = id("V", 5);
            throw new AssertionError("expected NPE");
        } catch (NullPointerException expected) {
        }
        Checks.assertEquals(log.toString(), "AIV", "JLS 15.26.1 evaluates array, index, RHS before null store NPE");

        // Method call evaluates arguments left-to-right even if target is null (NPE after args!).
        log.setLength(0);
        Test nullTarget = null;
        try {
            nullTarget.instanceMethod(id("1", 1), id("2", 2));
            throw new AssertionError("expected NPE");
        } catch (NullPointerException expected) {
        }
        Checks.assertEquals(log.toString(), "12", "JLS 15.12.4 evaluates args before null receiver NPE");

        log.setLength(0);
        Checks.assertEquals(sum3(id("x", 2), id("y", 3), id("z", 4)), 9, "sum3");
        Checks.assertEquals(log.toString(), "xyzcall", "arg eval before call");

        System.out.println("JLS.15.7.STRICT_EVAL_ORDER_COMPLEX passed");
    }

    int instanceMethod(int a, int b) {
        return a + b;
    }
}
