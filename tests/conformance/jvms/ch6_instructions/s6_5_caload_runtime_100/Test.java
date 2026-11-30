public class Test {
    public static void main(String[] args) {
        try {
            char[] a = null; char x = a[-1];
            throw new AssertionError("expected NullPointerException");
        } catch (NullPointerException expected) {}
        System.out.println("JVMS.6.5.CALOAD.RUNTIME-100 passed");
    }
}
