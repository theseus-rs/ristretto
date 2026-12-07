import java.util.concurrent.atomic.AtomicReference;

public class Test {
    private static final ScopedValue<String> USER = ScopedValue.newInstance();
    private static final ScopedValue<Integer> DEPTH = ScopedValue.newInstance();

    public static void main(String[] args) throws Exception {
        System.out.println("OUTER_BOUND:" + USER.isBound() + "|OR_ELSE:" + USER.orElse("none"));

        String res = ScopedValue.where(USER, "alice").where(DEPTH, 1).call(() -> {
            String outer = USER.get() + ":" + DEPTH.get();
            String inner = ScopedValue.where(USER, "bob").where(DEPTH, 2).call(() -> USER.get() + ":" + DEPTH.get());
            String after = USER.get() + ":" + DEPTH.get();
            return outer + "->" + inner + "->" + after;
        });
        System.out.println("SCOPED:" + res);
        System.out.println("AFTER_BOUND:" + USER.isBound());

        // Plain spawned thread does not inherit caller's ScopedValue bindings.
        AtomicReference<Boolean> childSawBound = new AtomicReference<>(true);
        ScopedValue.where(USER, "parent").run(() -> {
            Thread t = new Thread(() -> childSawBound.set(USER.isBound()));
            t.start();
            try {
                t.join();
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
        });
        System.out.println("CHILD_BOUND:" + childSawBound.get());
    }
}
