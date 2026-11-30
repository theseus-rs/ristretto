public class Test {
    static int cmp(int a, int b) { return a < b ? -1 : (a > b ? 1 : 0); }
    public static void main(String[] args) {
        if (cmp(-5, 3) != -1 || cmp(3, -5) != 1 || cmp(4, 4) != 0) throw new AssertionError("branch");
        System.out.println("JVMS.3.5 passed");
    }
}
