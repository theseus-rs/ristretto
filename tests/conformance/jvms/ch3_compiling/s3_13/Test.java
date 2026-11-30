public class Test {
    static int cleaned;
    static int run(boolean fail) {
        try {
            if (fail) throw new IllegalStateException();
            return 10;
        } finally {
            cleaned++;
        }
    }
    public static void main(String[] args) {
        if (run(false) != 10 || cleaned != 1) throw new AssertionError("normal finally");
        try {
            run(true);
            throw new AssertionError("expected exception");
        } catch (IllegalStateException expected) {}
        if (cleaned != 2) throw new AssertionError("abrupt finally");
        System.out.println("JVMS.3.13 passed");
    }
}
