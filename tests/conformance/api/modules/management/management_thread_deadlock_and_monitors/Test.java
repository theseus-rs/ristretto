import java.lang.management.*;
import java.util.Arrays;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.locks.LockSupport;
import java.util.concurrent.locks.ReentrantLock;
import support.Checks;

public class Test {
    private static Thread waiter(String name, ReentrantLock first, ReentrantLock second, CountDownLatch ready) {
        Thread thread = new Thread(() -> {
            first.lock();
            try {
                ready.countDown();
                ready.await();
                if (second.tryLock(20, TimeUnit.SECONDS)) second.unlock();
            } catch (InterruptedException expected) {
                // The observing thread interrupts both waits after checking the cycle.
            } finally {
                first.unlock();
            }
        }, name);
        thread.setDaemon(true);
        return thread;
    }

    private static void checkSynchronizerDeadlock(ThreadMXBean tm) throws Exception {
        ReentrantLock left = new ReentrantLock();
        ReentrantLock right = new ReentrantLock();
        CountDownLatch ready = new CountDownLatch(2);
        Thread a = waiter("left-owner", left, right, ready);
        Thread b = waiter("right-owner", right, left, ready);
        long[] expected = {a.getId(), b.getId()};
        a.start();
        b.start();
        try {
            long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(10);
            long[] found;
            while ((found = tm.findDeadlockedThreads()) == null && System.nanoTime() < deadline) {
                Thread.sleep(5);
            }
            Checks.assertTrue(found != null, "deadlock reported for ownable synchronizers");
            Arrays.sort(found);
            Arrays.sort(expected);
            Checks.assertTrue(Arrays.equals(expected, found), "both participants in cycle");
            Checks.assertTrue(tm.findMonitorDeadlockedThreads() == null, "monitor query excludes ownable locks");
            ThreadInfo[] info = tm.getThreadInfo(new long[]{a.getId(), b.getId()}, 4);
            Thread[] participants = {a, b};
            for (int i = 0; i < info.length; i++) {
                Thread owner = participants[1 - i];
                Checks.assertEquals(owner.getId(), info[i].getLockOwnerId(), "synchronizer owner ID");
                Checks.assertTrue(owner.getName().equals(info[i].getLockOwnerName()), "synchronizer owner name");
                Object blocker = LockSupport.getBlocker(participants[i]);
                Checks.assertTrue(blocker != null, "waiter has a park blocker");
                Checks.assertEquals(System.identityHashCode(blocker), info[i].getLockInfo().getIdentityHashCode(),
                        "management and LockSupport identify the same synchronizer");
            }
        } finally {
            a.interrupt();
            b.interrupt();
            a.join(5000);
            b.join(5000);
        }
        Checks.assertFalse(a.isAlive() || b.isAlive(), "interrupt releases the cycle");
        Checks.assertTrue(tm.findDeadlockedThreads() == null, "no remaining cycle");
    }

    public static void main(String[] args) throws Exception {
        ThreadMXBean tm = ManagementFactory.getThreadMXBean();
        if (tm.isThreadContentionMonitoringSupported()) {
            tm.setThreadContentionMonitoringEnabled(true);
            Checks.assertTrue(tm.isThreadContentionMonitoringEnabled(), "contention monitoring enabled");
        }

        final Object lock = new Object();
        long selfId = Thread.currentThread().getId();

        synchronized (lock) {
            // Trigger a brief timed wait so waitedCount >= 1 on this thread.
            lock.wait(10L);

            ThreadInfo[] dump = tm.dumpAllThreads(true, true);
            Checks.assertTrue(dump != null && dump.length >= 1, "dumpAllThreads non-empty");

            ThreadInfo selfInfo = null;
            for (ThreadInfo ti : dump) {
                if (ti != null && ti.getThreadId() == selfId) {
                    selfInfo = ti;
                    break;
                }
            }
            Checks.assertTrue(selfInfo != null, "self thread found in dumpAllThreads");
            Checks.assertTrue(selfInfo.getWaitedCount() >= 1L, "waitedCount incremented after wait");
            if (tm.isThreadContentionMonitoringEnabled()) {
                Checks.assertTrue(selfInfo.getWaitedTime() >= 0L, "waitedTime >= 0 when enabled");
            }
            Checks.assertTrue(
                selfInfo.getStackTrace() != null && selfInfo.getStackTrace().length >= 1,
                "stack trace non-empty"
            );

            if (tm.isObjectMonitorUsageSupported()) {
                MonitorInfo[] monitors = selfInfo.getLockedMonitors();
                Checks.assertTrue(monitors != null && monitors.length >= 1, "locked monitors reported");
                int expectedHash = System.identityHashCode(lock);
                boolean foundLock = false;
                for (MonitorInfo mi : monitors) {
                    if (mi.getIdentityHashCode() == expectedHash
                        && lock.getClass().getName().equals(mi.getClassName())) {
                        foundLock = true;
                        break;
                    }
                }
                Checks.assertTrue(foundLock, "held synchronized monitor found in MonitorInfo[]");
            }
        }

        Checks.assertTrue(tm.findMonitorDeadlockedThreads() == null, "no monitor deadlocks");
        Checks.assertTrue(tm.findDeadlockedThreads() == null, "no deadlocks");

        if (tm.isSynchronizerUsageSupported()) checkSynchronizerDeadlock(tm);

        if (tm.isThreadContentionMonitoringSupported()) {
            tm.setThreadContentionMonitoringEnabled(false);
            Checks.assertFalse(tm.isThreadContentionMonitoringEnabled(), "contention monitoring disabled");
        }

        System.out.println("API.MODULES.MANAGEMENT_THREAD_DEADLOCK_AND_MONITORS passed");
    }
}
