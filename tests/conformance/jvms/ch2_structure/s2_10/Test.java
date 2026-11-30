import java.util.concurrent.atomic.AtomicReference;
public class Test {
    public static void main(String[] args) throws InterruptedException {
        final AtomicReference<Throwable> seen = new AtomicReference<Throwable>();
        Thread t = new Thread(new Runnable() {
            @Override public void run() { throw new RuntimeException("uncaught-boom"); }
        });
        t.setUncaughtExceptionHandler(new Thread.UncaughtExceptionHandler() {
            @Override public void uncaughtException(Thread th, Throwable ex) { seen.set(ex); }
        });
        t.start();
        t.join();
        if (seen.get() == null || !"uncaught-boom".equals(seen.get().getMessage())) {
            throw new AssertionError("uncaught handler did not observe exception: " + seen.get());
        }
        System.out.println("JVMS.2.10 passed");
    }
}
