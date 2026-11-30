import java.util.concurrent.*;
import java.util.concurrent.atomic.AtomicInteger;
public class Test {
    public static void main(String[] args) throws Exception {
        AtomicInteger sum = new AtomicInteger();
        Thread vt = Thread.ofVirtual().start(() -> {
            if (!Thread.currentThread().isVirtual()) throw new AssertionError("not virtual");
            sum.addAndGet(10);
        });
        vt.join();
        try (ExecutorService ex = Executors.newVirtualThreadPerTaskExecutor()) {
            Future<Integer> f = ex.submit(() -> Thread.currentThread().isVirtual() ? 32 : 0);
            sum.addAndGet(f.get());
        }
        if (sum.get() != 42) throw new AssertionError("sum=" + sum.get());
        System.out.println("API.LANG.VIRTUAL_THREADS passed");
    }
}
