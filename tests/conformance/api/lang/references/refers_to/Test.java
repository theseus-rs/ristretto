import java.lang.ref.*;
import support.Checks;

public class Test {
    static PhantomReference<Object> allocPhantom(ReferenceQueue<Object> q) {
        return new PhantomReference<Object>(new Object(), q);
    }

    public static void main(String[] args) throws Exception {
        Object a = new Object();
        Object b = new Object();
        ReferenceQueue<Object> q = new ReferenceQueue<Object>();

        WeakReference<Object> wr = new WeakReference<Object>(a);
        SoftReference<Object> sr = new SoftReference<Object>(a);
        PhantomReference<Object> pr = new PhantomReference<Object>(a, q);

        Checks.assertTrue(wr.refersTo(a), "weak refersTo(a)");
        Checks.assertFalse(wr.refersTo(b), "weak !refersTo(b)");
        Checks.assertFalse(wr.refersTo(null), "weak !refersTo(null)");

        Checks.assertTrue(sr.refersTo(a), "soft refersTo(a)");
        Checks.assertFalse(sr.refersTo(null), "soft !refersTo(null)");

        Checks.assertTrue(pr.get() == null, "phantom get() is null");
        Checks.assertTrue(pr.refersTo(a), "phantom refersTo(a) is true even though get() is null");
        Checks.assertFalse(pr.refersTo(null), "phantom !refersTo(null) while alive");

        wr.clear();
        Checks.assertTrue(wr.refersTo(null), "cleared weak refersTo(null)");
        pr.clear();
        Checks.assertTrue(pr.refersTo(null), "cleared phantom refersTo(null)");

        PhantomReference<Object> deadPhantom = allocPhantom(q);
        long deadline = System.nanoTime() + 15_000_000_000L;
        while (!deadPhantom.refersTo(null) && System.nanoTime() < deadline) {
            byte[] churn = new byte[64 * 1024];
            if (churn[0] == 99) throw new AssertionError();
            System.gc();
            Thread.sleep(10L);
        }
        Checks.assertTrue(deadPhantom.refersTo(null), "collected phantom refersTo(null)");
        Checks.assertTrue(a != null && b != null, "keep a/b live");

        System.out.println("API.REF.REFERS_TO passed");
    }
}
