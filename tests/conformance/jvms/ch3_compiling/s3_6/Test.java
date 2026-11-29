public class Test {
    static double combine(int a, double b, int c) { return a + b + c; }
    public static void main(String[] args) {
        if (combine(2, 3.5, 4) != 9.5) throw new AssertionError("params");
        System.out.println("JVMS.3.6 passed");
    }
}
