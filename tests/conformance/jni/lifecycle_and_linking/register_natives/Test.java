public class Test {
    static {
        System.loadLibrary("jni_reg");
    }

    private static native void bindAll();
    private static native void unbindAll();
    private static native int customCompute(int a, int b);
    private synchronized native boolean checkSynchronizedAndStack(Test self);

    public boolean verifyMonitorAndFrame() {
        boolean holds = Thread.holdsLock(this);
        StackTraceElement[] trace = new Throwable().getStackTrace();
        boolean sawNative = false;
        for (int i = 0; i < trace.length; i++) {
            StackTraceElement el = trace[i];
            if ("checkSynchronizedAndStack".equals(el.getMethodName())
                && el.isNativeMethod()
                && "Test.java".equals(el.getFileName())) {
                sawNative = true;
                break;
            }
        }
        return holds && sawNative;
    }

    public static void main(String[] args) {
        try {
            customCompute(3, 4);
            System.out.println("BEFORE_BIND:UNEXPECTED_OK");
        } catch (UnsatisfiedLinkError e) {
            System.out.println("BEFORE_BIND:UNSATISFIED_LINK");
        }

        bindAll();
        System.out.println("AFTER_BIND:" + customCompute(6, 7));

        Test t = new Test();
        System.out.println("SYNC_AND_STACK:" + t.checkSynchronizedAndStack(t));
        System.out.println("LOCK_RELEASED:" + (!Thread.holdsLock(t)));

        unbindAll();
        try {
            customCompute(1, 2);
            System.out.println("AFTER_UNBIND:UNEXPECTED_OK");
        } catch (UnsatisfiedLinkError e) {
            System.out.println("AFTER_UNBIND:UNSATISFIED_LINK");
        }
    }
}
