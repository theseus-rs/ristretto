public class Test {
    public static void main(String[] args) {
        try {
            long[] a = new long[2]; long x = a[2];
            throw new AssertionError("expected ArrayIndexOutOfBoundsException");
        } catch (ArrayIndexOutOfBoundsException expected) {}
        System.out.println("JVMS.6.5.LALOAD.RUNTIME-110 passed");
    }
}
