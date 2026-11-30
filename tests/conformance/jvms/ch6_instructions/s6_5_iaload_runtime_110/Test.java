public class Test {
    public static void main(String[] args) {
        try {
            int[] a = new int[2]; int x = a[-1];
            throw new AssertionError("expected ArrayIndexOutOfBoundsException");
        } catch (ArrayIndexOutOfBoundsException expected) {}
        System.out.println("JVMS.6.5.IALOAD.RUNTIME-110 passed");
    }
}
