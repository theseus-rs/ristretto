public class Test {
    static native void missingNativeMethod();
    public static void main(String[] args) {
        try {
            missingNativeMethod();
            throw new AssertionError("unbound native succeeded");
        } catch (UnsatisfiedLinkError expected) {}
        System.out.println("JVMS.5.6 passed");
    }
}
