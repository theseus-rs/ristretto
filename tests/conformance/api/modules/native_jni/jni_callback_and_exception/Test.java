public class Test {
    static {
        System.loadLibrary("jni_cb");
    }

    public int transform(int v) {
        return v * 3 + 1;
    }

    private static native int invokeJavaCallback(Test target, int x);
    private static native void throwFromNative();

    public static void main(String[] args) {
        Test t = new Test();
        System.out.println("CB:" + invokeJavaCallback(t, 14));
        try {
            throwFromNative();
            System.out.println("THROW:UNEXPECTED_OK");
        } catch (IllegalArgumentException e) {
            System.out.println("THROW:" + e.getMessage());
        }
    }
}
