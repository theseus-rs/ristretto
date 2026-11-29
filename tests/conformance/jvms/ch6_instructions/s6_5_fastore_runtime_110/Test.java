public class Test {
    public static void main(String[] args) {
        try {
            float[] a = new float[2]; a[2] = 1.0f;
            throw new AssertionError("expected ArrayIndexOutOfBoundsException");
        } catch (ArrayIndexOutOfBoundsException expected) {}
        System.out.println("JVMS.6.5.FASTORE.RUNTIME-110 passed");
    }
}
