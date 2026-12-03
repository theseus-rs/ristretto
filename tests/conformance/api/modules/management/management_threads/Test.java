import java.lang.management.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        ThreadMXBean tm = ManagementFactory.getThreadMXBean();
        Checks.assertTrue(tm != null, "ThreadMXBean non-null");
        Checks.assertTrue(tm.getThreadCount() >= 1, "threadCount >= 1");
        Checks.assertTrue(tm.getPeakThreadCount() >= tm.getThreadCount(), "peak >= live");
        Checks.assertTrue(tm.getTotalStartedThreadCount() >= tm.getThreadCount(), "totalStarted >= live");

        long[] ids = tm.getAllThreadIds();
        Checks.assertTrue(ids != null && ids.length >= 1, "allThreadIds non-empty");
        long selfId = Thread.currentThread().getId();
        boolean foundSelf = false;
        for (long id : ids) {
            if (id == selfId) foundSelf = true;
        }
        Checks.assertTrue(foundSelf, "current thread id in getAllThreadIds()");

        ThreadInfo info = tm.getThreadInfo(selfId, 5);
        Checks.assertTrue(info != null, "ThreadInfo for current thread");
        Checks.assertEquals(info.getThreadId(), selfId, "ThreadInfo id");
        Checks.assertEquals(info.getThreadName(), Thread.currentThread().getName(), "ThreadInfo name");

        long[] deadlocked = tm.findDeadlockedThreads();
        Checks.assertTrue(deadlocked == null || deadlocked.length == 0, "no deadlocks");

        System.out.println("API.MODULES.MANAGEMENT_THREADS passed");
    }
}
