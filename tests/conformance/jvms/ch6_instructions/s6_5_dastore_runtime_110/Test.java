public class Test {
    public static void main(String[] args) {
        try {
            double[] a = new double[2]; a[-1] = 1.0;
            throw new AssertionError("expected ArrayIndexOutOfBoundsException");
        } catch (ArrayIndexOutOfBoundsException expected) {}
        System.out.println("JVMS.6.5.DASTORE.RUNTIME-110 passed");
    }
}
