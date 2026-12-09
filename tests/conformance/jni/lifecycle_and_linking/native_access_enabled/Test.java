public class Test {
    private static native int ping();

    public static void main(String[] args) {
        System.loadLibrary("jni_access");
        System.out.println("PING:" + ping());
    }
}
