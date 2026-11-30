import java.util.concurrent.atomic.*;
public class Test {
    public static void main(String[] args) {
        AtomicReference<String> ref = new AtomicReference<String>("a");
        if (!ref.compareAndSet("a", "b") || !"b".equals(ref.get())) throw new AssertionError("ref");
        AtomicStampedReference<String> sr = new AtomicStampedReference<String>("x", 1);
        if (!sr.compareAndSet("x", "y", 1, 2) || sr.getStamp() != 2 || !"y".equals(sr.getReference())) throw new AssertionError("stamped");
        AtomicIntegerArray aia = new AtomicIntegerArray(3);
        aia.set(1, 7);
        if (aia.addAndGet(1, 3) != 10) throw new AssertionError("aia");
        AtomicReferenceArray<String> ara = new AtomicReferenceArray<String>(2);
        ara.compareAndSet(0, null, "ok");
        if (!"ok".equals(ara.get(0))) throw new AssertionError("ara");
        System.out.println("API.CONCURRENT.ATOMICS_REFERENCE_ARRAY passed");
    }
}
