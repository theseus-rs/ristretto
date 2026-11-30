public class Test {
    public static void main(String[] args) {
        try {
            short[] a = new short[2]; short x = a[2];
            throw new AssertionError("expected ArrayIndexOutOfBoundsException");
        } catch (ArrayIndexOutOfBoundsException expected) {}
        System.out.println("JVMS.6.5.SALOAD.RUNTIME-110 passed");
    }
}
