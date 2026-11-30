public class Test {
    public static void main(String[] args) {
        try {
            int[] a = null; int n = a.length;
            throw new AssertionError("expected NullPointerException");
        } catch (NullPointerException expected) {}
        System.out.println("JVMS.6.5.ARRAYLENGTH.RUNTIME-100 passed");
    }
}
