public class Test {
    static class Bad { static { if (true) throw new IllegalStateException("wrap-me"); } }
    public static void main(String[] args) {
        try {
            new Bad();
            throw new AssertionError("succeeded");
        } catch (ExceptionInInitializerError e) {
            if (!(e.getCause() instanceof IllegalStateException)) throw new AssertionError("wrong cause");
        }
        System.out.println("JVMS.5.5.WRAP passed");
    }
}
