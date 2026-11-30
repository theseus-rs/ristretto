public class Test {
    public static void main(String[] args) {
        try {
            byte[] a = null; byte x = a[-1];
            throw new AssertionError("expected NullPointerException");
        } catch (NullPointerException expected) {}
        System.out.println("JVMS.6.5.BALOAD.RUNTIME-100 passed");
    }
}
