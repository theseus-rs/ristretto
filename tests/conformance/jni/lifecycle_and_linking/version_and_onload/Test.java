public class Test {
    private static native int getVersion();
    private static native int getOnLoadVersion();
    private static native int probeGetEnv(int requestedVersion);

    public static void main(String[] args) {
        System.loadLibrary("jni_ver_ok");
        System.out.println("GET_VERSION:" + Integer.toHexString(getVersion()));
        System.out.println("ONLOAD_RETURNED:" + Integer.toHexString(getOnLoadVersion()));
        System.out.println("GETENV_1_8:" + probeGetEnv(0x00010008));
        System.out.println("GETENV_INVALID:" + probeGetEnv(0x00990000));

        try {
            System.loadLibrary("jni_ver_bad");
            System.out.println("BAD_VER:UNEXPECTED_OK");
        } catch (UnsatisfiedLinkError e) {
            System.out.println("BAD_VER:UNSATISFIED_LINK");
        }

        try {
            System.loadLibrary("jni_ver_throw");
            System.out.println("THROW_ONLOAD:UNEXPECTED_OK");
        } catch (IllegalStateException e) {
            System.out.println("THROW_ONLOAD:" + e.getMessage());
        }
    }
}
