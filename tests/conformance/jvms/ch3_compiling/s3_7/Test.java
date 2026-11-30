public class Test {
    static int s(int x) { return x + 1; }
    int inst(int x) { return x + 2; }
    public static void main(String[] args) {
        Test t = new Test();
        if (s(5) != 6 || t.inst(5) != 7) throw new AssertionError("invocations");
        System.out.println("JVMS.3.7 passed");
    }
}
