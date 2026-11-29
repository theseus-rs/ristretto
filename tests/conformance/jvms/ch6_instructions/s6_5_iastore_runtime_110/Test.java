public class Test {
    public static void main(String[] args) {
        try {
            int[] a = new int[2]; a[2] = 1;
            throw new AssertionError("expected ArrayIndexOutOfBoundsException");
        } catch (ArrayIndexOutOfBoundsException expected) {}
        System.out.println("JVMS.6.5.IASTORE.RUNTIME-110 passed");
    }
}
