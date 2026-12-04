import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        Runtime rt = Runtime.getRuntime();
        Checks.assertThrows(NullPointerException.class, () -> rt.addShutdownHook(null), "null hook");
        Checks.assertThrows(NullPointerException.class, () -> rt.removeShutdownHook(null), "remove null hook");

        Thread removed = new Thread(() -> System.out.println("REMOVED_SHOULD_NOT_RUN"));
        rt.addShutdownHook(removed);
        Checks.assertThrows(IllegalArgumentException.class, () -> rt.addShutdownHook(removed), "duplicate hook");
        Checks.assertTrue(rt.removeShutdownHook(removed), "remove registered hook");
        Checks.assertFalse(rt.removeShutdownHook(removed), "remove already-removed hook");

        // Registering an already-running (live) thread must throw IllegalArgumentException.
        final CountDownLatch started = new CountDownLatch(1);
        final CountDownLatch release = new CountDownLatch(1);
        Thread running = new Thread(() -> {
            started.countDown();
            try {
                release.await(5, TimeUnit.SECONDS);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
        });
        running.start();
        Checks.assertTrue(started.await(5, TimeUnit.SECONDS), "running thread started");
        Checks.assertThrows(IllegalArgumentException.class, () -> rt.addShutdownHook(running), "running thread hook");
        release.countDown();
        running.join(5000);

        Thread active = new Thread(() -> System.out.println("HOOK_EXECUTED"));
        rt.addShutdownHook(active);
        System.out.println("JLS.12.8.SHUTDOWN_HOOKS_ORDER main");
        System.exit(0);
    }
}
