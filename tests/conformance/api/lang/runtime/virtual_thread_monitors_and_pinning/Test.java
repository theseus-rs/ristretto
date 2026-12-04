import jdk.internal.vm.Continuation;
import jdk.internal.vm.ContinuationScope;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    private static final Object SYNC_LOCK = new Object();
    private static int sharedCounter = 0;

    private static synchronized int syncMethodReentrant(int depth) {
        if (!Thread.holdsLock(Test.class)) {
            throw new AssertionError("expected holdsLock(Test.class)");
        }
        if (depth == 0) {
            return 1;
        }
        return 1 + syncMethodReentrant(depth - 1);
    }

    public static void main(String[] args) throws Exception {
        int feature = Runtime.version().feature();

        // 1. Check monitor pinning parity: JDK 21 pins monitors (onPinned=MONITOR), JDK 25 (JEP 491) yields!
        ContinuationScope scope = new ContinuationScope("pin-check");
        AtomicBoolean yieldedInSync = new AtomicBoolean();
        java.util.concurrent.atomic.AtomicReference<String> pinnedReason =
                new java.util.concurrent.atomic.AtomicReference<>("NONE");
        Continuation cont = new Continuation(scope, () -> {
            synchronized (SYNC_LOCK) {
                yieldedInSync.set(Continuation.yield(scope));
            }
        }) {
            @Override
            protected void onPinned(Pinned reason) {
                pinnedReason.set(reason.name());
            }
        };
        cont.run();
        if (!cont.isDone()) {
            cont.run();
        }
        boolean expectedYielded = feature >= 24;
        String expectedReason = feature < 24 ? "MONITOR" : "NONE";
        System.out.println("pinParityOk="
                + (yieldedInSync.get() == expectedYielded
                        && expectedReason.equals(pinnedReason.get())
                        && cont.isDone()));

        // 2. Synchronized block & synchronized method mutual exclusion + reentrancy across VTs
        List<Thread> workers = new ArrayList<>();
        AtomicInteger reentrantSum = new AtomicInteger();
        for (int i = 0; i < 16; i++) {
            workers.add(Thread.ofVirtual().start(() -> {
                for (int j = 0; j < 25; j++) {
                    synchronized (SYNC_LOCK) {
                        if (!Thread.holdsLock(SYNC_LOCK)) {
                            throw new AssertionError("missing holdsLock");
                        }
                        synchronized (SYNC_LOCK) {
                            sharedCounter++;
                        }
                    }
                }
                reentrantSum.addAndGet(syncMethodReentrant(3));
            }));
        }
        for (Thread t : workers) {
            t.join();
        }
        System.out.println("sharedCounter=" + sharedCounter);
        System.out.println("reentrantSum=" + reentrantSum.get());

        // 3. Object.wait / notifyAll / timed wait / interrupted wait on virtual threads
        Object waitLock = new Object();
        AtomicBoolean ready = new AtomicBoolean(false);
        CountDownLatch waitersEntered = new CountDownLatch(2);
        AtomicInteger wokenCount = new AtomicInteger();
        List<Thread> waiters = new ArrayList<>();
        for (int i = 0; i < 2; i++) {
            waiters.add(Thread.ofVirtual().start(() -> {
                synchronized (waitLock) {
                    waitersEntered.countDown();
                    while (!ready.get()) {
                        try {
                            waitLock.wait();
                        } catch (InterruptedException e) {
                            throw new AssertionError("unexpected interrupt", e);
                        }
                    }
                    wokenCount.incrementAndGet();
                }
            }));
        }
        waitersEntered.await();
        Thread.sleep(30);
        synchronized (waitLock) {
            ready.set(true);
            waitLock.notifyAll();
        }
        for (Thread t : waiters) {
            t.join();
        }
        System.out.println("wokenCount=" + wokenCount.get());

        // Timed wait and interrupted wait
        Object timedLock = new Object();
        AtomicBoolean timedDone = new AtomicBoolean();
        Thread timedVt = Thread.ofVirtual().start(() -> {
            synchronized (timedLock) {
                try {
                    timedLock.wait(20);
                    timedDone.set(Thread.holdsLock(timedLock));
                } catch (InterruptedException e) {
                    throw new AssertionError(e);
                }
            }
        });
        timedVt.join();
        System.out.println("timedWaitOk=" + timedDone.get());

        Object intLock = new Object();
        CountDownLatch inIntWait = new CountDownLatch(1);
        AtomicBoolean intCaught = new AtomicBoolean();
        AtomicBoolean intCleared = new AtomicBoolean();
        Thread intVt = Thread.ofVirtual().start(() -> {
            synchronized (intLock) {
                inIntWait.countDown();
                try {
                    intLock.wait();
                } catch (InterruptedException e) {
                    intCaught.set(true);
                    intCleared.set(!Thread.currentThread().isInterrupted());
                }
            }
        });
        inIntWait.await();
        Thread.sleep(30);
        intVt.interrupt();
        intVt.join();
        System.out.println("intWaitOk=" + (intCaught.get() && intCleared.get()));

        // 4. JDK 25 JEP 491 unpinned contention test: 8 VTs > 2 carriers contending on monitor + wait
        if (feature >= 24) {
            Object jep491Lock = new Object();
            final int vtCount = 8;
            CountDownLatch allWaiting = new CountDownLatch(vtCount);
            AtomicBoolean go = new AtomicBoolean(false);
            AtomicInteger finished = new AtomicInteger();
            List<Thread> jep491Threads = new ArrayList<>();
            for (int i = 0; i < vtCount; i++) {
                jep491Threads.add(Thread.ofVirtual().start(() -> {
                    synchronized (jep491Lock) {
                        allWaiting.countDown();
                        while (!go.get()) {
                            try {
                                jep491Lock.wait();
                            } catch (InterruptedException e) {
                                throw new AssertionError(e);
                            }
                        }
                        finished.incrementAndGet();
                    }
                }));
            }
            // All 8 virtual threads must enter wait() on a 2-carrier pool!
            allWaiting.await();
            // A 9th virtual thread acquires the monitor and wakes all 8 (proves carriers were freed!)
            Thread notifier = Thread.ofVirtual().start(() -> {
                synchronized (jep491Lock) {
                    go.set(true);
                    jep491Lock.notifyAll();
                }
            });
            notifier.join();
            for (Thread t : jep491Threads) {
                t.join();
            }
            System.out.println("jep491UnpinnedOk=" + (finished.get() == vtCount));
        } else {
            System.out.println("jep491UnpinnedOk=true");
        }
    }
}
