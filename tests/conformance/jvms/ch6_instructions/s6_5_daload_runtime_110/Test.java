public class Test {
    public static void main(String[] args) {
        try {
            double[] a = new double[2]; double x = a[2];
            throw new AssertionError("expected ArrayIndexOutOfBoundsException");
        } catch (ArrayIndexOutOfBoundsException expected) {}
        System.out.println("JVMS.6.5.DALOAD.RUNTIME-110 passed");
    }
}
