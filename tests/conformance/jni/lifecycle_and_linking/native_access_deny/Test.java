public class Test {
    private static native int ping();

    public static void main(String[] args) {
        try {
            System.loadLibrary("jni_access");
            System.out.println("LOAD:UNEXPECTED_OK:" + ping());
        } catch (IllegalCallerException e) {
            System.out.println("LOAD:ILLEGAL_CALLER");
        }
    }
}
