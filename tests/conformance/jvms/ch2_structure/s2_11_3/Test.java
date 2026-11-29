public class Test {
    public static void main(String[] args) {
        if (7 / 2 != 3 || -7 / 2 != -3 || 7 / -2 != -3 || -7 / -2 != 3) {
            throw new AssertionError("truncation toward zero");
        }
        System.out.println("JVMS.2.11.3 passed");
    }
}
