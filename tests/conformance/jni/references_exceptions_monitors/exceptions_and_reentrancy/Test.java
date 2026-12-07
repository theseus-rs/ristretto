public class Test {
    static {
        System.loadLibrary("jni_exc");
    }

    public static void javaThrows(String msg) {
        throw new IllegalStateException(msg);
    }

    public static int reentrantJava(int depth) {
        if (depth <= 0) {
            throw new ArithmeticException("leaf-boom");
        }
        return reentrantNative(depth - 1) + 1;
    }

    private static native void throwNewError(String msg);
    private static native void throwExisting(Throwable t);
    private static native String catchJavaExceptionInNative();
    private static native int reentrantNative(int depth);

    public static void main(String[] args) {
        try {
            throwNewError("from-throw-new");
            System.out.println("THROW_NEW:UNEXPECTED_OK");
        } catch (IllegalArgumentException e) {
            System.out.println("THROW_NEW:" + e.getMessage());
        }

        try {
            throwExisting(new UnsupportedOperationException("from-throw"));
            System.out.println("THROW:UNEXPECTED_OK");
        } catch (UnsupportedOperationException e) {
            System.out.println("THROW:" + e.getMessage());
        }

        System.out.println("CATCH_IN_C:" + catchJavaExceptionInNative());

        try {
            reentrantNative(2);
            System.out.println("REENTRANT:UNEXPECTED_OK");
        } catch (ArithmeticException e) {
            System.out.println("REENTRANT:" + e.getMessage());
        }
    }
}
