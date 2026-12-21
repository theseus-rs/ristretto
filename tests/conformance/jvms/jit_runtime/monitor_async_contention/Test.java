/**
 * Verifies monitor enter/exit under cross-thread contention, wait/notifyAll, and asynchronous
 * Thread.interrupt() -> InterruptedException delivery inside hot JIT-compiled synchronized methods.
 */
public class Test {
    private static final Object GATE = new Object();
    private static final Object COUNTER_LOCK = new Object();
    private static int sharedCounter = 0;
    private static volatile boolean waiterReady = false;
    private static volatile boolean waiterInterrupted = false;
    private static volatile boolean waiterLockClean = false;

    private static void hotContendedIncrement(int steps) {
        for (int i = 0; i < steps; i++) {
            synchronized (COUNTER_LOCK) {
                sharedCounter++;
            }
        }
    }

    private static void hotWaitUntilInterrupted() {
        try {
            synchronized (GATE) {
                // Warm up inner synchronized re-entry before waiting.
                int local = 0;
                for (int i = 0; i < 4000; i++) {
                    synchronized (GATE) {
                        local += (i & 3);
                    }
                }
                if (local < 0) {
                    throw new AssertionError("unreachable");
                }
                waiterReady = true;
                GATE.notifyAll();
                while (true) {
                    GATE.wait();
                }
            }
        } catch (InterruptedException e) {
            waiterInterrupted = true;
            waiterLockClean = !Thread.holdsLock(GATE);
        }
    }

    public static void main(String[] args) throws Exception {
        // Phase 1: Hot contended synchronized increments across multiple threads.
        Thread[] workers = new Thread[4];
        for (int t = 0; t < workers.length; t++) {
            workers[t] = new Thread(() -> hotContendedIncrement(5000));
            workers[t].start();
        }
        for (Thread w : workers) {
            w.join();
        }

        // Phase 2: Asynchronous interruption of a thread parked in wait() inside a hot JIT method.
        Thread waiter = new Thread(Test::hotWaitUntilInterrupted);
        waiter.start();
        synchronized (GATE) {
            while (!waiterReady) {
                GATE.wait(50);
            }
        }
        // Brief handoff so waiter enters GATE.wait() before interrupt.
        Thread.sleep(20);
        waiter.interrupt();
        waiter.join(5000);

        // Verify main thread can cleanly acquire GATE after waiter unwound from InterruptedException.
        boolean reacquired;
        synchronized (GATE) {
            reacquired = Thread.holdsLock(GATE);
        }

        System.out.println("COUNTER:" + sharedCounter);
        System.out.println("INTERRUPTED:" + waiterInterrupted + " CLEAN:" + waiterLockClean + " REACQ:" + reacquired);
        System.out.println("MAIN_CLEAN:" + !Thread.holdsLock(GATE) + "," + !Thread.holdsLock(COUNTER_LOCK));
    }
}
