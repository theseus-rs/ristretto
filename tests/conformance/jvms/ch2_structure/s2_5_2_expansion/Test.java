public class Test {
    static int deep(int n) {
        long a = n, b = n + 1, c = n + 2, d = n + 3;
        return (int) (a ^ b ^ c ^ d) + deep(n + 1);
    }
    public static void main(String[] args) {
        try {
            deep(0);
            throw new AssertionError("expected stack resource error");
        } catch (StackOverflowError | OutOfMemoryError expected) {}
        System.out.println("JVMS.2.5.2.EXPANSION passed");
    }
}
