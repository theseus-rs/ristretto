public class Test {
    void ping() {}
    public static void main(String[] args) {
        Test t = null;
        try {
            t.ping();
            throw new AssertionError("expected NPE");
        } catch (NullPointerException expected) {}
        System.out.println("JVMS.6.5.INVOKEVIRTUAL.RUNTIME-100 passed");
    }
}
