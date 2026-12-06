import java.lang.management.*;
import java.util.concurrent.CountDownLatch;
import support.Checks;

public class Test {
    private static void checkThreadSnapshot(ThreadMXBean mx, long self) throws InterruptedException {
        CountDownLatch ready = new CountDownLatch(1);
        CountDownLatch done = new CountDownLatch(1);
        Thread worker = new Thread(() -> {
            ready.countDown();
            try {
                done.await();
            } catch (InterruptedException e) {
                throw new AssertionError(e);
            }
        }, "snapshot-worker");
        worker.start();
        long workerId = worker.getId();
        try {
            ready.await();
            long[] ids = {workerId, Long.MAX_VALUE, self, workerId};
            ThreadInfo[] info = mx.getThreadInfo(ids, 0);
            Checks.assertEquals(ids.length, info.length, "one slot per requested thread");
            Checks.assertTrue(info[1] == null, "unknown thread");
            for (int index : new int[]{0, 2, 3}) {
                Checks.assertEquals(ids[index], info[index].getThreadId(), "thread order");
                Checks.assertEquals(0, info[index].getStackTrace().length, "zero-depth snapshot");
            }
            if (mx.isThreadCpuTimeSupported() && mx.isThreadCpuTimeEnabled()) {
                for (long id : new long[]{self, workerId}) {
                    Checks.assertTrue(mx.getThreadUserTime(id) >= 0, "live thread user time");
                    Checks.assertTrue(mx.getThreadCpuTime(id) >= 0, "live thread CPU time");
                }
                Checks.assertEquals(-1L, mx.getThreadCpuTime(Long.MAX_VALUE), "unknown thread CPU time");
            }
        } finally {
            done.countDown();
            worker.join();
        }
        Checks.assertTrue(mx.getThreadInfo(workerId) == null, "terminated thread info");
        if (mx.isThreadCpuTimeSupported() && mx.isThreadCpuTimeEnabled()) {
            Checks.assertEquals(-1L, mx.getThreadUserTime(workerId), "terminated thread user time");
        }
    }

    public static void main(String[] args) throws InterruptedException {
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

        checkThreadSnapshot(tm, selfId);

        long[] deadlocked = tm.findDeadlockedThreads();
        Checks.assertTrue(deadlocked == null || deadlocked.length == 0, "no deadlocks");

        System.out.println("API.MODULES.MANAGEMENT_THREADS passed");
    }
}
