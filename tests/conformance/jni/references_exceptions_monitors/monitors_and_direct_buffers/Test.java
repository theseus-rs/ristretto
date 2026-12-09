import java.nio.ByteBuffer;

public class Test {
    static {
        System.loadLibrary("jni_mon_nio");
    }

    private static native boolean runUnderNativeMonitor(Object lock, Runnable body);
    private static native ByteBuffer createNativeDirectBuffer(int size);
    private static native void freeNativeDirectBuffer(ByteBuffer buf);
    private static native long readNativeDirectBufferSum(ByteBuffer buf);
    private static native long inspectDirectBufferCapacity(ByteBuffer buf);
    private static native boolean hasDirectBufferAddress(ByteBuffer buf);
    private static native void fillDirectBufferInC(ByteBuffer buf, byte startVal);

    public static void main(String[] args) throws Exception {
        final Object lock = new Object();
        final int[] counter = new int[] { 0 };
        boolean heldInside = runUnderNativeMonitor(lock, new Runnable() {
            public void run() {
                if (!Thread.holdsLock(lock)) {
                    throw new AssertionError("expected monitor to be held");
                }
                counter[0] += 1;
            }
        });
        System.out.println("MON_HELD:" + heldInside + ":after=" + Thread.holdsLock(lock) + ":count=" + counter[0]);

        // Cross-thread synchronization between native MonitorEnter and Java synchronized.
        final int[] shared = new int[] { 0 };
        Thread t = new Thread(new Runnable() {
            public void run() {
                for (int i = 0; i < 200; i++) {
                    synchronized (lock) {
                        shared[0]++;
                    }
                }
            }
        });
        t.start();
        for (int i = 0; i < 200; i++) {
            runUnderNativeMonitor(lock, new Runnable() {
                public void run() {
                    shared[0]++;
                }
            });
        }
        t.join();
        System.out.println("MON_SHARED:" + shared[0]);

        // C-allocated NewDirectByteBuffer mutated from Java and verified in C.
        ByteBuffer cBuf = createNativeDirectBuffer(16);
        System.out.println("CBUF_CAP:" + cBuf.capacity() + ":jniCap=" + inspectDirectBufferCapacity(cBuf)
            + ":hasAddr=" + hasDirectBufferAddress(cBuf));
        for (int i = 0; i < 16; i++) {
            cBuf.put(i, (byte) (i + 1));
        }
        System.out.println("CBUF_SUM:" + readNativeDirectBufferSum(cBuf));
        freeNativeDirectBuffer(cBuf);

        // Java-allocated ByteBuffer.allocateDirect mutated in C and read in Java.
        ByteBuffer jBuf = ByteBuffer.allocateDirect(8);
        fillDirectBufferInC(jBuf, (byte) 10);
        StringBuilder sb = new StringBuilder();
        for (int i = 0; i < 8; i++) {
            if (i > 0) sb.append(',');
            sb.append(jBuf.get(i));
        }
        System.out.println("JBUF:" + sb + ":jniCap=" + inspectDirectBufferCapacity(jBuf));

        // Heap ByteBuffer has no direct address and capacity -1.
        ByteBuffer heapBuf = ByteBuffer.allocate(8);
        System.out.println("HEAP_BUF:hasAddr=" + hasDirectBufferAddress(heapBuf)
            + ":jniCap=" + inspectDirectBufferCapacity(heapBuf));
    }
}
