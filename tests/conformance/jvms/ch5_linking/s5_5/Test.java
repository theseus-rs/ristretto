public class Test {
    static class Broken {
        static int x = fail();
        static int fail() { throw new RuntimeException("boom"); }
    }
    public static void main(String[] args) {
        try {
            int ignored = Broken.x;
            throw new AssertionError("first use succeeded: " + ignored);
        } catch (ExceptionInInitializerError expected) {}
        try {
            int ignored = Broken.x;
            throw new AssertionError("second use succeeded: " + ignored);
        } catch (NoClassDefFoundError expected) {}
        System.out.println("JVMS.5.5 passed");
    }
}
