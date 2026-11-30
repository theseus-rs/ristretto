public class Test {
    interface I { void m(); }
    static class NativeImpl implements I { public native void m(); }
    public static void main(String[] args) {
        I obj = new NativeImpl();
        try {
            obj.m();
            throw new AssertionError("expected UnsatisfiedLinkError");
        } catch (UnsatisfiedLinkError expected) {}
        System.out.println("JVMS.6.5.INVOKEINTERFACE.RUNTIME-220 passed");
    }
}
