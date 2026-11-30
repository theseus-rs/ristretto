public class Test {
    static native void missingNative();
    public static void main(String[] args) {
        try {
            missingNative();
            throw new AssertionError("expected UnsatisfiedLinkError");
        } catch (UnsatisfiedLinkError expected) {}
        System.out.println("JVMS.6.5.INVOKESTATIC.RUNTIME-110 passed");
    }
}
