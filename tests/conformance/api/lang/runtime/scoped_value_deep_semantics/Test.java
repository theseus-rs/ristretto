import java.io.IOException;
import java.util.NoSuchElementException;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    private static final ScopedValue<String> KEY_A = ScopedValue.newInstance();
    private static final ScopedValue<Integer> KEY_B = ScopedValue.newInstance();
    private static final ScopedValue<String> KEY_NULL = ScopedValue.newInstance();

    public static void main(String[] args) throws Exception {
        // 1. Unbound semantics: get(), orElse(), orElseThrow()
        try {
            KEY_A.get();
            System.out.println("UNBOUND_GET:OK");
        } catch (NoSuchElementException e) {
            System.out.println("UNBOUND_GET:NSEE");
        }
        System.out.println("UNBOUND_ORELSE:" + KEY_A.orElse("fallback"));
        try {
            KEY_A.orElseThrow(() -> new IllegalStateException("missing-a"));
            System.out.println("UNBOUND_THROW:OK");
        } catch (IllegalStateException e) {
            System.out.println("UNBOUND_THROW:" + e.getMessage());
        }

        // 2. Explicit null binding: isBound() == true, get() == null, orElse() returns null (NOT fallback!)
        ScopedValue.where(KEY_NULL, null).run(() -> {
            System.out.println("NULL_BOUND:" + KEY_NULL.isBound()
                    + "|GET=" + KEY_NULL.get()
                    + "|ORELSE=" + KEY_NULL.orElse("not-used")
                    + "|ORELSETHROW=" + KEY_NULL.orElseThrow(IllegalStateException::new));
        });
        System.out.println("NULL_AFTER:" + KEY_NULL.isBound());

        // 3. Restoration after checked and unchecked exceptions during nested rebinding
        ScopedValue.where(KEY_A, "outer").where(KEY_B, 10).run(() -> {
            try {
                ScopedValue.where(KEY_A, "inner-checked").where(KEY_B, 20).call(() -> {
                    if (!"inner-checked".equals(KEY_A.get()) || KEY_B.get() != 20) {
                        throw new AssertionError("inner mismatch");
                    }
                    throw new IOException("boom-io");
                });
            } catch (IOException e) {
                System.out.println("AFTER_CHECKED:" + e.getMessage() + "|" + KEY_A.get() + ":" + KEY_B.get());
            }

            try {
                ScopedValue.where(KEY_A, "inner-runtime").run(() -> {
                    throw new IllegalArgumentException("boom-rt");
                });
            } catch (IllegalArgumentException e) {
                System.out.println("AFTER_UNCHECKED:" + e.getMessage() + "|" + KEY_A.get() + ":" + KEY_B.get());
            }
        });
        System.out.println("RESTORED_UNBOUND:" + KEY_A.isBound() + "," + KEY_B.isBound());

        // 4. Virtual thread isolation: concurrent virtual threads hold independent ScopedValues and do not inherit ambient bindings
        int count = 16;
        CountDownLatch start = new CountDownLatch(1);
        AtomicInteger okCount = new AtomicInteger();
        AtomicInteger leakedCount = new AtomicInteger();
        Thread[] vts = new Thread[count];

        ScopedValue.where(KEY_A, "ambient-parent").run(() -> {
            for (int i = 0; i < count; i++) {
                final int id = i;
                vts[i] = Thread.ofVirtual().start(() -> {
                    if (KEY_A.isBound()) {
                        leakedCount.incrementAndGet();
                    }
                    ScopedValue.where(KEY_A, "vt-" + id).where(KEY_B, id * 10).run(() -> {
                        try {
                            start.await(10, TimeUnit.SECONDS);
                        } catch (InterruptedException e) {
                            Thread.currentThread().interrupt();
                            return;
                        }
                        if (("vt-" + id).equals(KEY_A.get()) && KEY_B.get() == id * 10) {
                            okCount.incrementAndGet();
                        }
                    });
                });
            }
            start.countDown();
            for (Thread vt : vts) {
                try {
                    vt.join(10_000);
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                }
            }
        });
        System.out.println("VT_ISOLATION:OK=" + okCount.get() + ":LEAKED=" + leakedCount.get());
    }
}
