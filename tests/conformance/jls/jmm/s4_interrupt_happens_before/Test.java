import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import support.Checks;

public class Test {
    static int payload;
    static int observed;

    public static void main(String[] args) throws Exception {
        for (int iter = 0; iter < 40; iter++) {
            payload = 0;
            observed = -1;
            final int expected = iter + 100;
            final CountDownLatch ready = new CountDownLatch(1);
            Thread t = new Thread(() -> {
                ready.countDown();
                while (!Thread.currentThread().isInterrupted()) {
                    Thread.yield();
                }
                observed = payload;
                Checks.assertTrue(Thread.interrupted(), "interrupted() clears flag");
                Checks.assertFalse(Thread.currentThread().isInterrupted(), "flag cleared");
            });
            t.start();
            Checks.assertTrue(ready.await(5, TimeUnit.SECONDS), "ready");
            payload = expected;
            t.interrupt();
            t.join(5000);
            Checks.assertEquals(observed, expected, "interrupt HB payload visibility at " + iter);
        }
        System.out.println("JLS.17.4.INTERRUPT_HAPPENS_BEFORE passed");
    }
}
