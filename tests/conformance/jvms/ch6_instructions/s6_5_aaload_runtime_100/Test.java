public class Test {
    public static void main(String[] args) {
        try {
            Object[] a = null; Object x = a[-1];
            throw new AssertionError("expected NullPointerException");
        } catch (NullPointerException expected) {}
        System.out.println("JVMS.6.5.AALOAD.RUNTIME-100 passed");
    }
}
