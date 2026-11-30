public class Test {
    int x;
    public static void main(String[] args) {
        Test t = null;
        try {
            t.x = 5;
            throw new AssertionError("expected NPE");
        } catch (NullPointerException expected) {}
        System.out.println("JVMS.6.5.PUTFIELD.RUNTIME-100 passed");
    }
}
