public class Test {
    public static void main(String[] args) {
        try {
            int[] a = null; a[-1] = 1;
            throw new AssertionError("expected NullPointerException");
        } catch (NullPointerException expected) {}
        System.out.println("JVMS.6.5.IASTORE.RUNTIME-100 passed");
    }
}
