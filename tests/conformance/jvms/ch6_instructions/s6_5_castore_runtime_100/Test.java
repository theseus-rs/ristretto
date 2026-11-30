public class Test {
    public static void main(String[] args) {
        try {
            char[] a = null; a[-1] = 'a';
            throw new AssertionError("expected NullPointerException");
        } catch (NullPointerException expected) {}
        System.out.println("JVMS.6.5.CASTORE.RUNTIME-100 passed");
    }
}
