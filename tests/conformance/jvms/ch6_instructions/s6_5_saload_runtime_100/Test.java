public class Test {
    public static void main(String[] args) {
        try {
            short[] a = null; short x = a[-1];
            throw new AssertionError("expected NullPointerException");
        } catch (NullPointerException expected) {}
        System.out.println("JVMS.6.5.SALOAD.RUNTIME-100 passed");
    }
}
