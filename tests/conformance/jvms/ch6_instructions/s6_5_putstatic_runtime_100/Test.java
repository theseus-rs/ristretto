public class Test {
    static class Bad { static int x; static { if (true) throw new RuntimeException("boom"); } }
    public static void main(String[] args) {
        try {
            Bad.x = 5;
            throw new AssertionError("expected ExceptionInInitializerError");
        } catch (ExceptionInInitializerError expected) {}
        System.out.println("JVMS.6.5.PUTSTATIC.RUNTIME-100 passed");
    }
}
