public class Test {
    static {
        System.loadLibrary("jni_threads");
    }

    public static String describeCurrentThread() {
        Thread t = Thread.currentThread();
        return t.getName() + ":daemon=" + t.isDaemon();
    }

    private static native String runOnNativeOsThread(boolean asDaemon, String threadName);

    public static void main(String[] args) {
        System.out.println("REGULAR:" + runOnNativeOsThread(false, "jni-worker-1"));
        System.out.println("DAEMON:" + runOnNativeOsThread(true, "jni-daemon-1"));
    }
}
