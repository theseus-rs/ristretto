public class Test {
    interface I { void ping(); }
    public static void main(String[] args) {
        I x = null;
        try {
            x.ping();
            throw new AssertionError("expected NPE");
        } catch (NullPointerException expected) {}
        System.out.println("JVMS.6.5.INVOKEINTERFACE.RUNTIME-100 passed");
    }
}
