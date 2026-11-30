public class Test {
    public static void main(String[] args) {
        try {
            float[] a = null; a[-1] = 1.0f;
            throw new AssertionError("expected NullPointerException");
        } catch (NullPointerException expected) {}
        System.out.println("JVMS.6.5.FASTORE.RUNTIME-100 passed");
    }
}
