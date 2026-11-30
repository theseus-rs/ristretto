public class Test {
    public static void main(String[] args) {
        try {
            long[] a = null; long x = a[-1];
            throw new AssertionError("expected NullPointerException");
        } catch (NullPointerException expected) {}
        System.out.println("JVMS.6.5.LALOAD.RUNTIME-100 passed");
    }
}
