import java.util.concurrent.atomic.*;
public class Test {
    volatile int iv = 1;
    volatile long lv = 2L;
    volatile String rv = "a";
    public static void main(String[] args) {
        Test t = new Test();
        AtomicIntegerFieldUpdater<Test> iu = AtomicIntegerFieldUpdater.newUpdater(Test.class, "iv");
        AtomicLongFieldUpdater<Test> lu = AtomicLongFieldUpdater.newUpdater(Test.class, "lv");
        AtomicReferenceFieldUpdater<Test, String> ru = AtomicReferenceFieldUpdater.newUpdater(Test.class, String.class, "rv");
        if (!iu.compareAndSet(t, 1, 5) || lu.addAndGet(t, 8L) != 10L || !ru.compareAndSet(t, "a", "b")) {
            throw new AssertionError("updaters");
        }
        System.out.println("API.CONCURRENT.FIELD_UPDATERS passed");
    }
}
