public class Test {
    public static void main(String[] args) {
        int[] a = new int[4];
        a[2] = 77;
        if (a[2] != 77 || a[0] != 0) throw new AssertionError("array load/store");
        System.out.println("JVMS.2.11.2 passed");
    }
}
