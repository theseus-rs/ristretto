public class Test {
    public static void main(String[] args) {
        try {
            long[] a = new long[2]; a[-1] = 1L;
            throw new AssertionError("expected ArrayIndexOutOfBoundsException");
        } catch (ArrayIndexOutOfBoundsException expected) {}
        System.out.println("JVMS.6.5.LASTORE.RUNTIME-110 passed");
    }
}
