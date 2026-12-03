import finsupport.FinalizationHelper;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;

public class Test {
    static volatile Thread allocatingThread;
    static final AtomicBoolean wasDaemon = new AtomicBoolean();
    static final AtomicBoolean wasDifferentThread = new AtomicBoolean();
    static final AtomicBoolean monitorInitiallyFree = new AtomicBoolean();
    static final AtomicBoolean acquiredMonitor = new AtomicBoolean();
    static final CountDownLatch done = new CountDownLatch(1);

    static class Target {
        @Override
        protected void finalize() throws Throwable {
            Thread cur = Thread.currentThread();
            wasDaemon.set(cur.isDaemon());
            wasDifferentThread.set(cur != allocatingThread);
            monitorInitiallyFree.set(!Thread.holdsLock(this));
            synchronized (this) {
                acquiredMonitor.set(Thread.holdsLock(this));
            }
            done.countDown();
            super.finalize();
        }
    }

    static void alloc() {
        allocatingThread = Thread.currentThread();
        new Target();
    }

    static void testDaemonThreadAndMonitorFree() throws InterruptedException {
        alloc();
        // Trigger GC without System.runFinalization() so the primary daemon Finalizer thread
        // (rather than a non-daemon Secondary finalizer thread) executes finalize().
        long deadline = System.nanoTime() + 15_000_000_000L;
        while (done.getCount() != 0 && System.nanoTime() < deadline) {
            byte[] churn = new byte[64 * 1024];
            if (churn[0] == 123) {
                throw new AssertionError("unreachable");
            }
            System.gc();
            Thread.sleep(10L);
        }
        FinalizationHelper.check(done.await(5, TimeUnit.SECONDS), "finalizer did not run");
        FinalizationHelper.check(wasDaemon.get(), "primary finalizer thread must be a daemon thread");
        FinalizationHelper.check(wasDifferentThread.get(), "finalizer must run on a separate thread from allocator");
        FinalizationHelper.check(monitorInitiallyFree.get(), "JVM must not hold monitor on this when entering finalize()");
        FinalizationHelper.check(acquiredMonitor.get(), "finalize() must be able to synchronize on this");
    }

    public static void main(String[] args) throws Exception {
        testDaemonThreadAndMonitorFree();
        System.out.println("JLS.12.6.FINALIZER_THREAD_SEMANTICS passed");
    }
}
