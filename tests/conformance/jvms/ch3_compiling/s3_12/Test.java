public class Test {
    static int f(boolean fail) {
        try {
            if (fail) throw new RuntimeException("boom");
            return 1;
        } catch (RuntimeException e) {
            return 2;
        }
    }
    public static void main(String[] args) {
        if (f(false) != 1 || f(true) != 2) throw new AssertionError("exceptions");
        System.out.println("JVMS.3.12 passed");
    }
}
