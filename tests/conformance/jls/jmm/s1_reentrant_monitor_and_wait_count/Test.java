import support.Checks;

public class Test {
    private boolean ready = false;
    private boolean peerEntered = false;
    private boolean peerSawLockHeldAfterWake = false;

    private synchronized void nestedWait(int depth) throws InterruptedException {
        Checks.assertTrue(Thread.holdsLock(this), "holds lock at depth " + depth);
        if (depth > 1) {
            nestedWait(depth - 1);
            // After unwinding inner call, outer lock counts must STILL be held!
            Checks.assertTrue(Thread.holdsLock(this), "still holds lock after inner unwind at depth " + depth);
        } else {
            // At innermost depth (total lock count = 6 including outer synchronized block),
            // wait() must release ALL nested locks so peer can enter and notify.
            while (!ready) {
                this.wait();
            }
            Checks.assertTrue(Thread.holdsLock(this), "reacquired lock after wait()");
        }
    }

    public static void main(String[] args) throws Exception {
        final Test monitor = new Test();
        final Throwable[] peerError = new Throwable[1];

        Thread peer = new Thread(() -> {
            try {
                // Acquire monitor while main thread is waiting (proves ALL nested locks were released)
                synchronized (monitor) {
                    monitor.peerEntered = true;
                    monitor.ready = true;
                    monitor.notifyAll();
                }
            } catch (Throwable t) {
                peerError[0] = t;
            }
        });

        synchronized (monitor) {
            synchronized (monitor) {
                peer.start();
                // 2 synchronized blocks + 4 recursive synchronized method frames = lock count 6
                monitor.nestedWait(4);
                Checks.assertTrue(Thread.holdsLock(monitor), "still holds lock in inner block after nestedWait");
            }
            // Exiting inner synchronized block must NOT release the monitor while outer block is active!
            Checks.assertTrue(Thread.holdsLock(monitor), "still holds lock in outer block (count restored to 6)");
            // Verify another thread cannot hold the monitor until outer block exits
            Thread probe = new Thread(() -> {
                synchronized (monitor) {
                    monitor.peerSawLockHeldAfterWake = true;
                }
            });
            probe.start();
            Thread.sleep(30);
            Checks.assertFalse(monitor.peerSawLockHeldAfterWake, "probe blocked while outer reentrant lock held");
            // Release outer lock after leaving block; probe will join after
            monitor.notifyAll();
        }
        Checks.assertFalse(Thread.holdsLock(monitor), "fully released after outermost block");

        peer.join(5000);
        if (peerError[0] != null) {
            throw new AssertionError("peer thread failed", peerError[0]);
        }
        Checks.assertTrue(monitor.peerEntered, "peer entered monitor during nested wait()");

        // Wait briefly for probe to complete after monitor was fully released
        long deadline = System.currentTimeMillis() + 5000;
        while (!monitor.peerSawLockHeldAfterWake && System.currentTimeMillis() < deadline) {
            Thread.sleep(5);
        }
        Checks.assertTrue(monitor.peerSawLockHeldAfterWake, "probe acquired monitor once outermost lock released");

        System.out.println("JLS.17.1.REENTRANT_MONITOR_AND_WAIT_COUNT passed");
    }
}
