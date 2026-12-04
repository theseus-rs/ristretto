import java.util.concurrent.*;
import support.Checks;

public class Test {
    static final class DelayedItem implements Delayed {
        final String name;
        final long triggerNanos;

        DelayedItem(String name, long delayMs) {
            this.name = name;
            this.triggerNanos = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(delayMs);
        }

        @Override public long getDelay(TimeUnit unit) {
            return unit.convert(triggerNanos - System.nanoTime(), TimeUnit.NANOSECONDS);
        }
        @Override public int compareTo(Delayed o) {
            return Long.compare(this.triggerNanos, ((DelayedItem) o).triggerNanos);
        }
    }

    public static void main(String[] args) throws Exception {
        ArrayBlockingQueue<Integer> abq = new ArrayBlockingQueue<Integer>(2);
        Checks.assertTrue(abq.offer(1) && abq.offer(2), "offer within cap");
        Checks.assertFalse(abq.offer(3), "offer full returns false");
        Checks.assertEquals(abq.take().intValue(), 1, "ABQ FIFO");

        PriorityBlockingQueue<Integer> pbq = new PriorityBlockingQueue<Integer>();
        pbq.put(30); pbq.put(10); pbq.put(20);
        Checks.assertEquals(pbq.take().intValue(), 10, "PBQ min 1");
        Checks.assertEquals(pbq.take().intValue(), 20, "PBQ min 2");

        DelayQueue<DelayedItem> dq = new DelayQueue<DelayedItem>();
        dq.put(new DelayedItem("second", 40));
        dq.put(new DelayedItem("first", 5));
        Checks.assertEquals(dq.take().name, "first", "DelayQueue first");
        Checks.assertEquals(dq.take().name, "second", "DelayQueue second");

        final SynchronousQueue<String> sq = new SynchronousQueue<String>();
        Thread producer = new Thread(() -> {
            try { sq.put("handoff"); } catch (InterruptedException e) { Thread.currentThread().interrupt(); }
        });
        producer.start();
        Checks.assertEquals(sq.take(), "handoff", "SynchronousQueue handoff");
        producer.join(5000);

        final LinkedTransferQueue<String> ltq = new LinkedTransferQueue<String>();
        Thread consumer = new Thread(() -> {
            try { Checks.assertEquals(ltq.take(), "direct", "LTQ take"); }
            catch (InterruptedException e) { Thread.currentThread().interrupt(); }
        });
        consumer.start();
        ltq.transfer("direct");
        consumer.join(5000);

        System.out.println("API.CONCURRENT.BLOCKING_QUEUES passed");
    }
}
