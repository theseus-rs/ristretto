import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    @SuppressWarnings("deprecation")
    public static void main(String[] args) throws Exception {
        // 1. Test suspend() and resume()
        final CountDownLatch started = new CountDownLatch(1);
        final AtomicBoolean keepRunning = new AtomicBoolean(true);
        final AtomicInteger counter = new AtomicInteger(0);

        Thread worker = new Thread(new Runnable() {
            @Override
            public void run() {
                started.countDown();
                while (keepRunning.get()) {
                    counter.incrementAndGet();
                    Thread.yield();
                }
            }
        });
        worker.setDaemon(true);
        worker.start();

        boolean workerStarted = started.await(5, TimeUnit.SECONDS);
        // Wait until counter starts advancing
        long deadline = System.currentTimeMillis() + 5000;
        while (counter.get() == 0 && System.currentTimeMillis() < deadline) {
            Thread.sleep(5);
        }
        worker.suspend();
        // Allow any in-flight increment before the safepoint to finish
        Thread.sleep(30);
        int pausedAt = counter.get();
        Thread.sleep(60);
        int stillPausedAt = counter.get();
        boolean paused = (pausedAt == stillPausedAt);

        worker.resume();
        deadline = System.currentTimeMillis() + 5000;
        while (counter.get() <= stillPausedAt && System.currentTimeMillis() < deadline) {
            Thread.sleep(5);
        }
        boolean resumed = counter.get() > stillPausedAt;
        keepRunning.set(false);
        worker.join(5000);

        System.out.println("suspend.started=" + workerStarted);
        System.out.println("suspend.paused=" + paused);
        System.out.println("suspend.resumed=" + resumed);
        System.out.println("suspend.joined=" + !worker.isAlive());

        // 2. Test stop() delivering ThreadDeath
        final CountDownLatch stopReady = new CountDownLatch(1);
        final AtomicBoolean caughtThreadDeath = new AtomicBoolean(false);
        Thread stopTarget = new Thread(new Runnable() {
            @Override
            public void run() {
                stopReady.countDown();
                try {
                    while (true) {
                        Thread.sleep(50);
                    }
                } catch (ThreadDeath td) {
                    caughtThreadDeath.set(true);
                    throw td;
                } catch (InterruptedException ignored) {
                }
            }
        });
        stopTarget.setDaemon(true);
        stopTarget.start();
        stopReady.await(5, TimeUnit.SECONDS);
        Thread.sleep(20);
        stopTarget.stop();
        stopTarget.join(5000);

        System.out.println("stop.caughtThreadDeath=" + caughtThreadDeath.get());
        System.out.println("stop.terminated=" + !stopTarget.isAlive());
    }
}
