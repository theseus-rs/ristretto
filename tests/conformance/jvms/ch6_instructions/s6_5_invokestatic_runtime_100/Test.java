public class Test {
    static class Bad { static { if (true) throw new RuntimeException("boom"); } static void ping() {} }
    public static void main(String[] args) {
        try {
            Bad.ping();
            throw new AssertionError("expected ExceptionInInitializerError");
        } catch (ExceptionInInitializerError expected) {}
        System.out.println("JVMS.6.5.INVOKESTATIC.RUNTIME-100 passed");
    }
}
