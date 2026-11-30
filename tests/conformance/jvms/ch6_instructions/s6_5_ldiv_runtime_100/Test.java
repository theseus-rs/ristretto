public class Test {
    public static void main(String[] args) {
        long z = 0L;
        try {
            long v = 10L / z;
            throw new AssertionError("ldiv by zero: " + v);
        } catch (ArithmeticException expected) {}
        System.out.println("JVMS.6.5.LDIV.RUNTIME-100 passed");
    }
}
