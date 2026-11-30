public class Test {
    public static void main(String[] args) {
        long z = 0L;
        try {
            long v = 10L % z;
            throw new AssertionError("lrem by zero: " + v);
        } catch (ArithmeticException expected) {}
        System.out.println("JVMS.6.5.LREM.RUNTIME-100 passed");
    }
}
