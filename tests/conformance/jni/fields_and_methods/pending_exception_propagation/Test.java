public class Test {
    static {
        System.loadLibrary("jni_pending_exc");
    }

    public static class Target {
        public int boom() {
            throw new IllegalStateException("from-java-boom");
        }

        public int javaLayer(int remaining) {
            if (remaining <= 0) {
                throw new IllegalArgumentException("deep-reentrant-exc");
            }
            return reentrantLayer(this, remaining);
        }
    }

    private static native int callAndPropagate(Target target);
    private static native String callCatchAndClear(Target target);
    private static native void throwNewFromNative(String internalClassName, String message);
    private static native int reentrantLayer(Target target, int depth);

    public static void main(String[] args) {
        Target t = new Target();

        try {
            callAndPropagate(t);
            System.out.println("PROP:UNEXPECTED_OK");
        } catch (IllegalStateException e) {
            System.out.println("PROP:" + e.getMessage());
        }

        System.out.println("CLEARED:" + callCatchAndClear(t));

        try {
            throwNewFromNative("java/lang/UnsupportedOperationException", "native-uoe");
            System.out.println("THROWNEW:UNEXPECTED_OK");
        } catch (UnsupportedOperationException e) {
            System.out.println("THROWNEW:" + e.getMessage());
        }

        try {
            reentrantLayer(t, 4);
            System.out.println("REENTRANT:UNEXPECTED_OK");
        } catch (IllegalArgumentException e) {
            System.out.println("REENTRANT:" + e.getMessage());
        }
    }
}
