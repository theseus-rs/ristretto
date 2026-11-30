public class Test {
    public static void main(String[] args) {
        try {
            Object[] a = new Object[2]; Object x = a[2];
            throw new AssertionError("expected ArrayIndexOutOfBoundsException");
        } catch (ArrayIndexOutOfBoundsException expected) {}
        System.out.println("JVMS.6.5.AALOAD.RUNTIME-110 passed");
    }
}
