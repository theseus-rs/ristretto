public class Test {
    static int depth;
    static int recurse(int n) {
        depth = n;
        return recurse(n + 1) + 1;
    }
    public static void main(String[] args) {
        try {
            recurse(0);
            throw new AssertionError("expected StackOverflowError");
        } catch (StackOverflowError expected) {
            if (depth <= 0) throw new AssertionError("did not recurse");
        }
        System.out.println("JVMS.2.5.2 passed");
    }
}
