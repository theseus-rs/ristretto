import java.lang.ref.*;
import java.util.WeakHashMap;
import support.Checks;

public class Test {
    static WeakReference<Object> allocWeak(ReferenceQueue<Object> q) {
        return new WeakReference<Object>(new Object(), q);
    }

    static void putEphemeralKey(WeakHashMap<Object, String> map) {
        map.put(new Object(), "ephemeral");
    }

    public static void main(String[] args) throws Exception {
        // Manual clear & enqueue
        ReferenceQueue<Object> manualQ = new ReferenceQueue<Object>();
        Object live = new Object();
        WeakReference<Object> manual = new WeakReference<Object>(live, manualQ);
        Checks.assertTrue(manual.get() == live, "live referent");
        Checks.assertTrue(manual.enqueue(), "first manual enqueue returns true");
        Checks.assertFalse(manual.enqueue(), "second manual enqueue returns false");
        Checks.assertTrue(manualQ.poll() == manual, "polled manually enqueued ref");
        manual.clear();
        Checks.assertTrue(manual.get() == null, "cleared");

        // GC clearing + enqueue
        ReferenceQueue<Object> q = new ReferenceQueue<Object>();
        WeakReference<Object> wr = allocWeak(q);
        WeakHashMap<Object, String> map = new WeakHashMap<Object, String>();
        Object strongKey = new Object();
        map.put(strongKey, "keep");
        putEphemeralKey(map);

        long deadline = System.nanoTime() + 15_000_000_000L;
        boolean enqueued = false;
        while ((!enqueued || map.size() > 1) && System.nanoTime() < deadline) {
            byte[] churn = new byte[64 * 1024];
            if (churn[0] == 99) throw new AssertionError();
            System.gc();
            if (!enqueued && q.poll() == wr) {
                enqueued = true;
            }
            Thread.sleep(10L);
        }
        Checks.assertTrue(wr.get() == null, "WeakReference cleared by GC");
        Checks.assertTrue(enqueued, "WeakReference enqueued by GC");
        Checks.assertEquals(map.size(), 1, "WeakHashMap evicted unreachable key");
        Checks.assertEquals(map.get(strongKey), "keep", "strong key retained");

        System.out.println("API.REF.WEAK_REFERENCE_LIFECYCLE passed");
    }
}
