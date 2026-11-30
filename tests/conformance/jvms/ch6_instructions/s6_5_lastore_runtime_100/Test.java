public class Test {
    public static void main(String[] args) {
        try {
            long[] a = null; a[-1] = 1L;
            throw new AssertionError("expected NullPointerException");
        } catch (NullPointerException expected) {}
        System.out.println("JVMS.6.5.LASTORE.RUNTIME-100 passed");
    }
}
