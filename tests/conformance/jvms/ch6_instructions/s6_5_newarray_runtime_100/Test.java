public class Test {
    public static void main(String[] args) {
        int n = -1;
        try {
            int[] a = new int[n];
            throw new AssertionError("negative newarray: " + a.length);
        } catch (NegativeArraySizeException expected) {}
        System.out.println("JVMS.6.5.NEWARRAY.RUNTIME-100 passed");
    }
}
