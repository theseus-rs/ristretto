import java.lang.ref.*;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        final ReferenceQueue<Object> q = new ReferenceQueue<Object>();
        Checks.assertTrue(q.poll() == null, "empty poll");
        Checks.assertTrue(q.remove(20) == null, "timeout remove returns null");
        Checks.assertThrows(IllegalArgumentException.class, () -> q.remove(-1), "negative timeout");

        // Enqueue wakes blocked remove()
        final Object obj = new Object();
        final WeakReference<Object> ref = new WeakReference<Object>(obj, q);
        final CountDownLatch started = new CountDownLatch(1);
        final Reference<?>[] received = new Reference<?>[1];
        Thread waiter = new Thread(() -> {
            started.countDown();
            try {
                received[0] = q.remove(5000);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
        });
        waiter.start();
        Checks.assertTrue(started.await(5, TimeUnit.SECONDS), "waiter started");
        Thread.sleep(20);
        ref.enqueue();
        waiter.join(5000);
        Checks.assertTrue(received[0] == ref, "remove(timeout) woke and returned enqueued ref");

        // Interrupting blocked remove() throws InterruptedException
        final AtomicBoolean interrupted = new AtomicBoolean();
        final CountDownLatch started2 = new CountDownLatch(1);
        Thread waiter2 = new Thread(() -> {
            started2.countDown();
            try {
                q.remove();
            } catch (InterruptedException e) {
                interrupted.set(true);
            }
        });
        waiter2.start();
        Checks.assertTrue(started2.await(5, TimeUnit.SECONDS), "waiter2 started");
        Thread.sleep(20);
        waiter2.interrupt();
        waiter2.join(5000);
        Checks.assertTrue(interrupted.get(), "remove() threw InterruptedException");

        System.out.println("API.REF.REFERENCE_QUEUE_BLOCKING passed");
    }
}
