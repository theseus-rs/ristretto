public class Test {
    public static void main(String[] args) {
        double a = 3.5, b = -2.0;
        if (a * b != -7.0) throw new AssertionError("double mul");
        System.out.println("JVMS.3.3 passed");
    }
}
