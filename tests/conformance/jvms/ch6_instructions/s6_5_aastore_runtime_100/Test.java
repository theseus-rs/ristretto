public class Test {
    public static void main(String[] args) {
        try {
            Object[] a = null; a[-1] = null;
            throw new AssertionError("expected NullPointerException");
        } catch (NullPointerException expected) {}
        System.out.println("JVMS.6.5.AASTORE.RUNTIME-100 passed");
    }
}
