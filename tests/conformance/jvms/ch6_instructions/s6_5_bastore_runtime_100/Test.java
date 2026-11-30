public class Test {
    public static void main(String[] args) {
        try {
            byte[] a = null; a[-1] = 1;
            throw new AssertionError("expected NullPointerException");
        } catch (NullPointerException expected) {}
        System.out.println("JVMS.6.5.BASTORE.RUNTIME-100 passed");
    }
}
