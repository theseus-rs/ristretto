public class Test {
    public static void main(String[] args) {
        int neg = -1;
        try {
            int[][] a = new int[2][neg];
            throw new AssertionError("negative multianewarray: " + a.length);
        } catch (NegativeArraySizeException expected) {}
        System.out.println("JVMS.6.5.MULTIANEWARRAY.RUNTIME-100 passed");
    }
}
