public class Test {
    static class Bad { static { if (true) throw new RuntimeException("boom"); } }
    public static void main(String[] args) {
        try {
            new Bad();
            throw new AssertionError("expected ExceptionInInitializerError");
        } catch (ExceptionInInitializerError expected) {}
        System.out.println("JVMS.6.5.NEW.RUNTIME-100 passed");
    }
}
