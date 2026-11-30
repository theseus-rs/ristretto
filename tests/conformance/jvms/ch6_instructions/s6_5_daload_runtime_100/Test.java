public class Test {
    public static void main(String[] args) {
        try {
            double[] a = null; double x = a[-1];
            throw new AssertionError("expected NullPointerException");
        } catch (NullPointerException expected) {}
        System.out.println("JVMS.6.5.DALOAD.RUNTIME-100 passed");
    }
}
