import java.util.NoSuchElementException;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.atomic.AtomicReference;
import java.util.concurrent.locks.LockSupport;

public class Test {
    private static final ScopedValue<String> USER = ScopedValue.newInstance();
    private static final ScopedValue<Integer> REQ_ID = ScopedValue.newInstance();

    public static void main(String[] args) throws Exception {
        // Unbound checks on primordial main thread (exercises Thread.findScopedValueBindings)
        System.out.println("initialBound=" + USER.isBound());
        System.out.println("orElse=" + USER.orElse("guest"));
        boolean threwUnbound = false;
        try {
            USER.get();
        } catch (NoSuchElementException e) {
            threwUnbound = true;
        }
        System.out.println("threwUnbound=" + threwUnbound);

        // Basic run, call, nested rebinding, and multi-key binding
        String callResult = ScopedValue.where(USER, "alice").where(REQ_ID, 100).call(() -> {
            String outer = USER.get() + ":" + REQ_ID.get();
            String inner = ScopedValue.where(USER, "bob").call(() -> USER.get() + ":" + REQ_ID.get());
            String restored = USER.get() + ":" + REQ_ID.get();
            return outer + "|" + inner + "|" + restored;
        });
        System.out.println("callResult=" + callResult);
        System.out.println("afterCallBound=" + USER.isBound());

        // Exception restoration
        boolean caught = false;
        try {
            ScopedValue.where(USER, "outer").run(() -> {
                try {
                    ScopedValue.where(USER, "inner").run(() -> {
                        if (!"inner".equals(USER.get())) {
                            throw new AssertionError("bad inner");
                        }
                        throw new IllegalStateException("boom");
                    });
                } catch (IllegalStateException e) {
                    System.out.println("afterInnerThrow=" + USER.get());
                    throw e;
                }
            });
        } catch (IllegalStateException e) {
            caught = true;
        }
        System.out.println("caught=" + caught + " afterOuterThrowBound=" + USER.isBound());

        // Virtual thread with yield/park preserving ScopedValue across unmount & resume
        CountDownLatch parked = new CountDownLatch(1);
        AtomicReference<String> vtOut = new AtomicReference<>();
        Thread vt = Thread.ofVirtual().start(() -> {
            ScopedValue.where(USER, "vt-user").where(REQ_ID, 77).run(() -> {
                String before = USER.get() + ":" + REQ_ID.get();
                parked.countDown();
                LockSupport.park();
                String after = USER.get() + ":" + REQ_ID.get();
                vtOut.set(before + "->" + after);
            });
        });
        parked.await();
        Thread.sleep(30);
        LockSupport.unpark(vt);
        vt.join();
        System.out.println("vtOut=" + vtOut.get());
    }
}
