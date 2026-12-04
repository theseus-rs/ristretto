import java.util.Map;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

public class Test {
    static void awaitLatch(CountDownLatch started, CountDownLatch release) {
        started.countDown();
        try {
            release.await(10, TimeUnit.SECONDS);
        } catch (InterruptedException ignored) {
            Thread.currentThread().interrupt();
        }
    }

    static boolean containsMethod(StackTraceElement[] trace, String className, String methodName) {
        if (trace == null) {
            return false;
        }
        for (StackTraceElement elem : trace) {
            if (className.equals(elem.getClassName()) && methodName.equals(elem.getMethodName())) {
                return true;
            }
        }
        return false;
    }

    public static void main(String[] args) throws Exception {
        final CountDownLatch started = new CountDownLatch(1);
        final CountDownLatch release = new CountDownLatch(1);
        Thread worker = new Thread(new Runnable() {
            @Override
            public void run() {
                awaitLatch(started, release);
            }
        }, "stack-trace-worker");
        worker.start();
        try {
            if (!started.await(10, TimeUnit.SECONDS)) {
                throw new AssertionError("worker did not start");
            }
            // Wait briefly for the worker to enter awaitLatch/release.await.
            StackTraceElement[] trace = null;
            for (int i = 0; i < 50; i++) {
                trace = worker.getStackTrace();
                if (containsMethod(trace, "Test", "awaitLatch")) {
                    break;
                }
                Thread.sleep(10);
            }
            if (!containsMethod(trace, "Test", "awaitLatch")) {
                throw new AssertionError("worker.getStackTrace() missing Test.awaitLatch");
            }

            Map<Thread, StackTraceElement[]> all = Thread.getAllStackTraces();
            if (!all.containsKey(Thread.currentThread())) {
                throw new AssertionError("getAllStackTraces() missing current thread");
            }
            StackTraceElement[] workerFromAll = all.get(worker);
            if (!containsMethod(workerFromAll, "Test", "awaitLatch")) {
                throw new AssertionError("getAllStackTraces() missing worker Test.awaitLatch");
            }
        } finally {
            release.countDown();
            worker.join(10_000);
        }
        if (worker.getStackTrace().length != 0) {
            throw new AssertionError("terminated thread should have empty stack trace");
        }
        System.out.println("API.LANG.THREAD_STACK_TRACES passed");
    }
}
