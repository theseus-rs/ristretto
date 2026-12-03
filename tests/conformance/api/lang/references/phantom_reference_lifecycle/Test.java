import java.lang.ref.*;
import support.Checks;

public class Test {
    static PhantomReference<Object> allocPhantom(ReferenceQueue<Object> q) {
        return new PhantomReference<Object>(new Object(), q);
    }

    public static void main(String[] args) throws Exception {
        ReferenceQueue<Object> q = new ReferenceQueue<Object>();
        Object strong = new Object();
        PhantomReference<Object> liveRef = new PhantomReference<Object>(strong, q);
        Checks.assertTrue(liveRef.get() == null, "PhantomReference.get() always null");

        // Clearing before referent dies prevents GC enqueue
        PhantomReference<Object> clearedRef = allocPhantom(q);
        clearedRef.clear();

        PhantomReference<Object> gcRef = allocPhantom(q);
        long deadline = System.nanoTime() + 15_000_000_000L;
        Reference<?> polled = null;
        while (polled == null && System.nanoTime() < deadline) {
            byte[] churn = new byte[64 * 1024];
            if (churn[0] == 99) throw new AssertionError();
            System.gc();
            polled = q.poll();
            if (polled == null) Thread.sleep(10L);
        }
        Checks.assertTrue(polled == gcRef, "gcRef enqueued");
        Checks.assertTrue(q.poll() == null, "clearedRef and liveRef not enqueued");
        Checks.assertTrue(strong != null, "keep strong alive");

        System.out.println("API.REF.PHANTOM_REFERENCE_LIFECYCLE passed");
    }
}
