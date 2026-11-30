public class Test {
    public static void main(String[] args) {
        int n = -1;
        try {
            String[] a = new String[n];
            throw new AssertionError("negative anewarray: " + a.length);
        } catch (NegativeArraySizeException expected) {}
        System.out.println("JVMS.6.5.ANEWARRAY.RUNTIME-100 passed");
    }
}
