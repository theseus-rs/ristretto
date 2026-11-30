public class Test {
    private native void unbound();
    public static void main(String[] args) {
        try {
            new Test().unbound();
            throw new AssertionError("expected UnsatisfiedLinkError");
        } catch (UnsatisfiedLinkError expected) {}
        System.out.println("JVMS.6.5.INVOKESPECIAL.RUNTIME-210 passed");
    }
}
