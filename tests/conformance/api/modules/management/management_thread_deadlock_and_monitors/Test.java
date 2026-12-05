import java.lang.management.*;
import support.Checks;

public class Test {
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

        if (tm.isThreadContentionMonitoringSupported()) {
            tm.setThreadContentionMonitoringEnabled(false);
            Checks.assertFalse(tm.isThreadContentionMonitoringEnabled(), "contention monitoring disabled");
        }

        System.out.println("API.MODULES.MANAGEMENT_THREAD_DEADLOCK_AND_MONITORS passed");
    }
}
