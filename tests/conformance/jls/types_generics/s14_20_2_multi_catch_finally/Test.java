public class Test {
    static int trace = 0;
    static int run(boolean il) {
        try {
            if (il) throw new IllegalArgumentException();
            throw new ArithmeticException();
        } catch (IllegalArgumentException | ArithmeticException e) {
            trace += 10;
            return il ? 1 : 2;
        } finally {
            trace += 1;
        }
    }
    public static void main(String[] args) {
        if (run(true) != 1 || run(false) != 2 || trace != 22) throw new AssertionError("trace=" + trace);
        System.out.println("JLS.14.20.2.MULTI_CATCH_FINALLY passed");
    }
}
