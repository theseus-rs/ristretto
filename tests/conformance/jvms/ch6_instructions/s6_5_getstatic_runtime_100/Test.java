public class Test {
    static class Bad { static int x = 1; static { if (true) throw new RuntimeException("boom"); } }
    public static void main(String[] args) {
        try {
            int v = Bad.x;
            throw new AssertionError("succeeded: " + v);
        } catch (ExceptionInInitializerError expected) {}
        System.out.println("JVMS.6.5.GETSTATIC.RUNTIME-100 passed");
    }
}
