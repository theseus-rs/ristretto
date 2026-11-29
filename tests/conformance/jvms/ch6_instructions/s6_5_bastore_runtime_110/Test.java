public class Test {
    public static void main(String[] args) {
        try {
            byte[] a = new byte[2]; a[2] = 1;
            throw new AssertionError("expected ArrayIndexOutOfBoundsException");
        } catch (ArrayIndexOutOfBoundsException expected) {}
        System.out.println("JVMS.6.5.BASTORE.RUNTIME-110 passed");
    }
}
