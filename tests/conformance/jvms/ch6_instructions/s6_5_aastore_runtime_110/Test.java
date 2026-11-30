public class Test {
    public static void main(String[] args) {
        try {
            Object[] a = new Object[2]; a[-1] = null;
            throw new AssertionError("expected ArrayIndexOutOfBoundsException");
        } catch (ArrayIndexOutOfBoundsException expected) {}
        System.out.println("JVMS.6.5.AASTORE.RUNTIME-110 passed");
    }
}
