public class Test {
    static int[] make(int n) { return new int[]{n, n + 1, n + 2}; }
    public static void main(String[] args) {
        int[] r = make(10);
        if (r.length != 3 || r[0] != 10 || r[2] != 12) throw new AssertionError("normal return");
        System.out.println("JVMS.2.6.4 passed");
    }
}
