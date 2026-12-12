public class IsolatedHelper {
    public static void loadLib() {
        System.loadLibrary("jni_cl_iso");
    }

    public static native int ping();
    public static native Class<?> findCustomClass();
    public static native void throwCustomException() throws Throwable;
    public static native Class<?> findByName(String name);
    public static native Class<?> defineDuplicate(String name, ClassLoader loader, byte[] bytes);
}
