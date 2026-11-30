import java.util.concurrent.atomic.AtomicInteger;
public class Test {
    static final AtomicInteger count = new AtomicInteger();
    static class Reentrant {
        static int before;
        static int after;
        static Reentrant instance;
        static {
            count.incrementAndGet();
            before = readStatic();
            instance = new Reentrant();
            after = 99;
        }
        static int readStatic() { return after + 1; }
    }
    public static void main(String[] args) {
        if (Reentrant.after != 99 || Reentrant.before != 1 || Reentrant.instance == null || count.get() != 1) {
            throw new AssertionError("reentrant init");
        }
        System.out.println("JVMS.5.5.REENTRANT passed");
    }
}
