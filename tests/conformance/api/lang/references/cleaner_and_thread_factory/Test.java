import java.lang.ref.Cleaner;
import java.util.concurrent.ThreadFactory;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import support.Checks;

public class Test {
    static void registerEphemeral(Cleaner cleaner, Runnable action) {
        cleaner.register(new Object(), action);
    }

    public static void main(String[] args) throws Exception {
        final AtomicBoolean factoryUsed = new AtomicBoolean();
        final AtomicBoolean ranOnCustomThread = new AtomicBoolean();
        final AtomicInteger count = new AtomicInteger();

        ThreadFactory tf = r -> {
            factoryUsed.set(true);
            Thread t = new Thread(r, "custom-cleaner-worker");
            t.setDaemon(true);
            return t;
        };
        Cleaner cleaner = Cleaner.create(tf);
        Checks.assertTrue(factoryUsed.get(), "ThreadFactory invoked by Cleaner.create(tf)");

        registerEphemeral(cleaner, () -> {
            ranOnCustomThread.set("custom-cleaner-worker".equals(Thread.currentThread().getName()));
            count.incrementAndGet();
        });

        long deadline = System.nanoTime() + 15_000_000_000L;
        while (count.get() == 0 && System.nanoTime() < deadline) {
            byte[] churn = new byte[64 * 1024];
            if (churn[0] == 99) throw new AssertionError();
            System.gc();
            Thread.sleep(10L);
        }
        Checks.assertEquals(count.get(), 1, "cleaner action ran once");
        Checks.assertTrue(ranOnCustomThread.get(), "cleaner ran on custom ThreadFactory thread");

        // Null checks per Javadoc
        Checks.assertThrows(NullPointerException.class, () -> Cleaner.create(null), "null factory");
        Checks.assertThrows(NullPointerException.class, () -> cleaner.register(null, () -> {}), "null obj");
        Checks.assertThrows(NullPointerException.class, () -> cleaner.register(new Object(), null), "null action");

        System.out.println("API.REF.CLEANER_AND_THREAD_FACTORY passed");
    }
}
