public class Test {
    public static void main(String[] args) {
        try {
            float[] a = new float[2]; float x = a[2];
            throw new AssertionError("expected ArrayIndexOutOfBoundsException");
        } catch (ArrayIndexOutOfBoundsException expected) {}
        System.out.println("JVMS.6.5.FALOAD.RUNTIME-110 passed");
    }
}
