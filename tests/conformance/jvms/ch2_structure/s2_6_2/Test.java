public class Test {
    static int sub(int a, int b) { return a - b; }
    public static void main(String[] args) {
        if (sub(10, 3) != 7 || sub(3, 10) != -7) throw new AssertionError("operand stack order");
        System.out.println("JVMS.2.6.2 passed");
    }
}
