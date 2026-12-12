public class Test {
    private static native int noOnLoadPing();
    private static native String getOnLoadThreadName();

    public static void main(String[] args) throws Exception {
        System.loadLibrary("jni_no_onload");
        System.out.println("NO_ONLOAD:" + noOnLoadPing());

        try {
            System.loadLibrary("jni_ver_1_1");
            System.out.println("VER_1_1:OK");
        } catch (UnsatisfiedLinkError e) {
            System.out.println("VER_1_1:ULE");
        }

        final Throwable[] err = new Throwable[1];
        Thread worker = new Thread(new Runnable() {
            @Override
            public void run() {
                try {
                    System.loadLibrary("jni_onload_thread");
                } catch (Throwable t) {
                    err[0] = t;
                }
            }
        }, "onload-worker");
        worker.start();
        worker.join();
        if (err[0] != null) {
            throw new RuntimeException(err[0]);
        }
        System.out.println("ONLOAD_THREAD:" + getOnLoadThreadName());
    }
}
