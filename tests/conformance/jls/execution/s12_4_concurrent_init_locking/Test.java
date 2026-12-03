import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import support.Checks;

public class Test {
    static final AtomicInteger clinitRuns = new AtomicInteger();
    static final CountDownLatch enteredClinit = new CountDownLatch(1);
    static final CountDownLatch allowFinish = new CountDownLatch(1);
    static volatile int reentrantRead = -1;

    static class SlowInit {
        static int VALUE = 0;
        static {
            clinitRuns.incrementAndGet();
            VALUE = 111;
            // Re-entrant access by initializing thread must not deadlock and sees partial state.
            reentrantRead = readValue();
            enteredClinit.countDown();
            try {
                allowFinish.await(5, TimeUnit.SECONDS);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
            VALUE = 999;
        }

        static int readValue() {
            return VALUE;
        }
    }

    public static void main(String[] args) throws Exception {
        final int[] observed = new int[4];
        Thread[] peers = new Thread[4];

        Thread starter = new Thread(() -> {
            int v = SlowInit.VALUE;
            Checks.assertEquals(v, 999, "starter sees final VALUE");
        });
        starter.start();
        Checks.assertTrue(enteredClinit.await(5, TimeUnit.SECONDS), "starter entered clinit");

        for (int i = 0; i < peers.length; i++) {
            final int idx = i;
            peers[i] = new Thread(() -> {
                observed[idx] = SlowInit.VALUE;
            });
            peers[i].start();
        }
        Thread.sleep(30);
        allowFinish.countDown();
        starter.join(5000);
        for (int i = 0; i < peers.length; i++) {
            peers[i].join(5000);
            Checks.assertEquals(observed[i], 999, "peer " + i + " must observe completed clinit state");
        }
        Checks.assertEquals(clinitRuns.get(), 1, "clinit must execute exactly once");
        Checks.assertEquals(reentrantRead, 111, "re-entrant read observed intermediate value");
        System.out.println("JLS.12.4.CONCURRENT_INIT_LOCKING passed");
    }
}
