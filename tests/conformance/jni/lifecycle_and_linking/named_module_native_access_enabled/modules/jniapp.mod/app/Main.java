package app;

public class Main {
    private static native int ping();

    public static void main(String[] args) {
        System.out.println("MOD:" + Main.class.getModule().getName());
        System.loadLibrary("jni_mod_access");
        System.out.println("LOAD:OK:" + ping());
    }
}
