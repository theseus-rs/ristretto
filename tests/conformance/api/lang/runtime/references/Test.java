import java.lang.ref.*;
public class Test {
    public static void main(String[] args) {
        Object strong = new Object();
        ReferenceQueue<Object> q = new ReferenceQueue<Object>();
        WeakReference<Object> wr = new WeakReference<Object>(strong, q);
        SoftReference<Object> sr = new SoftReference<Object>(strong);
        PhantomReference<Object> pr = new PhantomReference<Object>(strong, q);
        if (wr.get() != strong || sr.get() != strong || pr.get() != null) throw new AssertionError("get");
        wr.clear();
        if (wr.get() != null) throw new AssertionError("clear");
        System.out.println("API.LANG.REFERENCES passed");
    }
}
