public class Test {
    public static void main(String[] args) {
        try {
            int[] a = null; int x = a[-1];
            throw new AssertionError("expected NullPointerException");
        } catch (NullPointerException expected) {}
        System.out.println("JVMS.6.5.IALOAD.RUNTIME-100 passed");
    }
}
