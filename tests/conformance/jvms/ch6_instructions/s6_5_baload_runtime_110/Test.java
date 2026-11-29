public class Test {
    public static void main(String[] args) {
        try {
            byte[] a = new byte[2]; byte x = a[2];
            throw new AssertionError("expected ArrayIndexOutOfBoundsException");
        } catch (ArrayIndexOutOfBoundsException expected) {}
        System.out.println("JVMS.6.5.BALOAD.RUNTIME-110 passed");
    }
}
