import java.util.concurrent.*;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.locks.LockSupport;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        // Phaser 2-phase barrier with dynamic deregistration
        final Phaser phaser = new Phaser(1);
        final AtomicInteger hits = new AtomicInteger();
        phaser.register();
        Thread worker = new Thread(() -> {
            hits.incrementAndGet();
            phaser.arriveAndAwaitAdvance();
            hits.incrementAndGet();
            phaser.arriveAndDeregister();
        });
        worker.start();
        int p0 = phaser.arriveAndAwaitAdvance();
        Checks.assertEquals(p0, 1, "phase advanced to 1");
        worker.join(5000);
        phaser.arriveAndDeregister();
        Checks.assertTrue(phaser.isTerminated(), "phaser terminated");
        Checks.assertEquals(hits.get(), 2, "worker completed both phases");

        // Exchanger bilateral swap
        final Exchanger<String> ex = new Exchanger<String>();
        final String[] peerGot = new String[1];
        Thread peer = new Thread(() -> {
            try {
                peerGot[0] = ex.exchange("from-peer", 5, TimeUnit.SECONDS);
            } catch (Exception e) {
                throw new RuntimeException(e);
            }
        });
        peer.start();
        String mainGot = ex.exchange("from-main", 5, TimeUnit.SECONDS);
        peer.join(5000);
        Checks.assertEquals(mainGot, "from-peer", "main received peer value");
        Checks.assertEquals(peerGot[0], "from-main", "peer received main value");

        // LockSupport unpark-before-park permit semantics (unpark does not stack)
        LockSupport.unpark(Thread.currentThread());
        LockSupport.park(); // returns immediately consuming permit
        LockSupport.parkNanos(1_000_000L); // 1ms timed park returns cleanly

        System.out.println("API.CONCURRENT.PHASER_EXCHANGER_LOCKSUPPORT passed");
    }
}
