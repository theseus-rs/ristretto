public class Test {
    public static void main(String[] args) {
        try {
            float[] a = null; float x = a[-1];
            throw new AssertionError("expected NullPointerException");
        } catch (NullPointerException expected) {}
        System.out.println("JVMS.6.5.FALOAD.RUNTIME-100 passed");
    }
}
