public class Test {
    static {
        System.loadLibrary("jni_vthread");
    }

    private static native boolean isVirtual(Object obj);

    public static void main(String[] args) throws Exception {
        System.out.println("PLATFORM:" + isVirtual(Thread.currentThread()));
        System.out.println("NULL:" + isVirtual(null));
        System.out.println("NON_THREAD:" + isVirtual("not-a-thread"));

        final boolean[] insideResult = new boolean[1];
        Thread vt = Thread.ofVirtual().unstarted(new Runnable() {
            public void run() {
                insideResult[0] = isVirtual(Thread.currentThread());
            }
        });
        System.out.println("VT_OBJ:" + isVirtual(vt));
        vt.start();
        vt.join();
        System.out.println("VT_INSIDE:" + insideResult[0]);
    }
}
