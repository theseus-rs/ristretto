import java.util.concurrent.atomic.*;
public class Test {
    public static void main(String[] args) {
        AtomicInteger ai = new AtomicInteger(10);
        if (!ai.compareAndSet(10, 15) || ai.compareAndSet(10, 20) || ai.addAndGet(5) != 20) throw new AssertionError("ai");
        AtomicLong al = new AtomicLong(100L);
        if (al.getAndIncrement() != 100L || al.get() != 101L) throw new AssertionError("al");
        AtomicBoolean ab = new AtomicBoolean(false);
        if (!ab.compareAndSet(false, true) || !ab.get()) throw new AssertionError("ab");
        System.out.println("API.CONCURRENT.ATOMICS_PRIMITIVE passed");
    }
}
