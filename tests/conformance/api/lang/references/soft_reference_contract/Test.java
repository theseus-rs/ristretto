import java.lang.ref.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        ReferenceQueue<Object> q = new ReferenceQueue<Object>();
        Object obj = new Object();
        SoftReference<Object> sr = new SoftReference<Object>(obj, q);
        Checks.assertTrue(sr.get() == obj, "SoftReference returns strongly reachable referent");
        System.gc();
        Checks.assertTrue(sr.get() == obj, "strongly reachable SoftReference survives GC");
        Checks.assertTrue(sr.enqueue(), "manual enqueue succeeds");
        Checks.assertTrue(q.poll() == sr, "polled from queue");
        sr.clear();
        Checks.assertTrue(sr.get() == null, "clear() nulls referent");
        Checks.assertFalse(sr.enqueue(), "re-enqueue returns false");
        System.out.println("API.REF.SOFT_REFERENCE_CONTRACT passed");
    }
}
