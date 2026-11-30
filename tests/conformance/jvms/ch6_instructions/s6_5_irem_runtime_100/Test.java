public class Test {
    public static void main(String[] args) {
        int z = 0;
        try {
            int v = 10 % z;
            throw new AssertionError("rem by zero: " + v);
        } catch (ArithmeticException expected) {}
        System.out.println("JVMS.6.5.IREM.RUNTIME-100 passed");
    }
}
