public class Test {
    private void secret() {}
    public static void main(String[] args) {
        Test t = null;
        try {
            t.secret();
            throw new AssertionError("expected NPE");
        } catch (NullPointerException expected) {}
        System.out.println("JVMS.6.5.INVOKESPECIAL.RUNTIME-100 passed");
    }
}
