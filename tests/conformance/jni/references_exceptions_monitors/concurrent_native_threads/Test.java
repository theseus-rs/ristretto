import java.util.Arrays;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;

public class Test {
    static {
        System.loadLibrary("jni_mt");
    }

    private static final AtomicInteger totalSteps = new AtomicInteger(0);
    private static final AtomicReference<Thread> holderThread = new AtomicReference<Thread>();
    private static volatile boolean holderSawThreadGroup = false;
    private static volatile boolean holderHeldLock = false;
    private static final CountDownLatch readyLatch = new CountDownLatch(1);
    private static final CountDownLatch releaseLatch = new CountDownLatch(1);

    public static boolean recordWorkerStep(int workerId) {
        Thread cur = Thread.currentThread();
        if (cur.getThreadGroup() == null) {
            return false;
        }
        if (cur.getContextClassLoader() != null) {
            return false;
        }
        if (!cur.getName().equals("jni-worker-" + workerId)) {
            return false;
        }
        totalSteps.incrementAndGet();
        return true;
    }

    public static void onMonitorHolderReady(Object lockObj) {
        Thread cur = Thread.currentThread();
        holderSawThreadGroup = (cur.getThreadGroup() != null);
        holderHeldLock = Thread.holdsLock(lockObj);
        holderThread.set(cur);
        readyLatch.countDown();
        try {
            releaseLatch.await(5, TimeUnit.SECONDS);
        } catch (InterruptedException ie) {
            Thread.currentThread().interrupt();
        }
    }

    private static native boolean runConcurrentWorkers(int[][] perWorkerArrs, int iterations);
    private static native boolean startMonitorDetachThread(Object lockObj);
    private static native boolean joinMonitorDetachThread();

    public static void main(String[] args) throws Exception {
        int[][] perWorker = new int[4][1];
        boolean workersOk = runConcurrentWorkers(perWorker, 10);
        int[] counts = new int[] {
            perWorker[0][0], perWorker[1][0], perWorker[2][0], perWorker[3][0]
        };
        System.out.println("WORKERS_OK:" + workersOk);
        System.out.println("TOTAL_STEPS:" + totalSteps.get());
        System.out.println("COUNTS:" + Arrays.toString(counts));

        final Object lock = new Object();
        boolean startedOk = startMonitorDetachThread(lock);
        boolean ready = readyLatch.await(5, TimeUnit.SECONDS);
        Thread holder = holderThread.get();
        boolean aliveBeforeDetach = (holder != null && holder.isAlive());

        // Release the native thread asynchronously so `holder.join(5000)` genuinely blocks and
        // wakes up when `DetachCurrentThread` runs.
        Thread releaser = new Thread(new Runnable() {
            public void run() {
                try {
                    Thread.sleep(50);
                } catch (InterruptedException ignored) {
                }
                releaseLatch.countDown();
            }
        });
        releaser.start();

        if (holder != null) {
            holder.join(5000);
        }
        releaser.join(5000);
        boolean enteredOk = joinMonitorDetachThread();
        boolean lockAcquiredAfterDetach = false;
        synchronized (lock) {
            lockAcquiredAfterDetach = true;
        }
        System.out.println("MONITOR_STARTED:" + startedOk);
        System.out.println("MONITOR_READY:" + ready);
        System.out.println("MONITOR_ENTERED:" + enteredOk);
        System.out.println("HOLDER_NONNULL:" + (holder != null));
        System.out.println("HOLDER_GROUP:" + holderSawThreadGroup);
        System.out.println("HOLDER_HELD_LOCK:" + holderHeldLock);
        System.out.println("HOLDER_ALIVE_BEFORE:" + aliveBeforeDetach);
        System.out.println("HOLDER_ALIVE_AFTER:" + (holder != null && holder.isAlive()));
        System.out.println("LOCK_AFTER_DETACH:" + lockAcquiredAfterDetach);
    }
}
