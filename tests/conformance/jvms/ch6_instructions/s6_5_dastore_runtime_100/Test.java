public class Test {
    public static void main(String[] args) {
        try {
            double[] a = null; a[-1] = 1.0;
            throw new AssertionError("expected NullPointerException");
        } catch (NullPointerException expected) {}
        System.out.println("JVMS.6.5.DASTORE.RUNTIME-100 passed");
    }
}
