public class Test {
    static boolean subRan;
    static class BadParent { static { if (true) throw new RuntimeException("parent-fail"); } }
    static class Sub extends BadParent { static { subRan = true; } }
    public static void main(String[] args) {
        try {
            new Sub();
            throw new AssertionError("succeeded");
        } catch (ExceptionInInitializerError expected) {}
        if (subRan) throw new AssertionError("subclass clinit ran");
        try {
            new Sub();
            throw new AssertionError("second attempt succeeded");
        } catch (NoClassDefFoundError expected) {}
        System.out.println("JVMS.5.5.FAILED_PARENT passed");
    }
}
