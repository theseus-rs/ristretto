import java.lang.invoke.MethodHandles;
import java.lang.ref.WeakReference;
import java.lang.reflect.Array;
import java.lang.reflect.Method;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    static final class Node {
        final int value;
        final Node next;
        final byte[] payload;

        Node(int value, Node next, int payloadSize) {
            this.value = value;
            this.next = next;
            this.payload = new byte[payloadSize];
            if (payloadSize > 0) {
                this.payload[0] = (byte) value;
                this.payload[payloadSize - 1] = (byte) (value ^ 0x5A);
            }
        }
    }

    public static long stressAggressiveGcSafepoints(int rounds, int depth) {
        long checksum = 0;
        for (int r = 0; r < rounds; r++) {
            Node head = buildChain(depth, r);
            checksum += verifyChain(head, depth, r);
            // Force exception unwind under live JIT roots
            try {
                throwOnOdd(r, head);
            } catch (IllegalStateException ex) {
                checksum += ex.getMessage().length();
            }
        }
        return checksum;
    }

    private static Node buildChain(int depth, int seed) {
        if (depth <= 0) {
            return null;
        }
        Node child = buildChain(depth - 1, seed + 1);
        return new Node(seed + depth, child, 64 + ((seed + depth) & 127));
    }

    private static long verifyChain(Node node, int expectedDepth, int seed) {
        long sum = 0;
        int d = expectedDepth;
        int s = seed;
        while (node != null) {
            int expectedVal = s + d;
            if (node.value != expectedVal) {
                throw new AssertionError("corrupt node value: " + node.value + " != " + expectedVal);
            }
            if (node.payload[0] != (byte) expectedVal
                || node.payload[node.payload.length - 1] != (byte) (expectedVal ^ 0x5A)) {
                throw new AssertionError("corrupt payload bytes");
            }
            sum += node.value;
            node = node.next;
            d--;
            s++;
        }
        if (d != 0) {
            throw new AssertionError("truncated chain, remaining=" + d);
        }
        return sum;
    }

    private static void throwOnOdd(int r, Node liveRoot) {
        if ((r & 1) == 1 && liveRoot != null) {
            throw new IllegalStateException("odd-" + liveRoot.value);
        }
    }

    public interface Operator {
        long apply(long x);
    }

    public static class BaseOp implements Operator {
        @Override
        public long apply(long x) {
            return x * 3 + 1;
        }
    }

    public static class OverrideOp extends BaseOp {
        @Override
        public long apply(long x) {
            return x * 5 + 7;
        }
    }

    private static long runHotLoop(BaseOp op, int iterations) {
        long acc = 0;
        for (int i = 0; i < iterations; i++) {
            acc += op.apply(i);
        }
        return acc;
    }

    private static final Method DEFINE_HIDDEN_METHOD;
    private static final Object EMPTY_CLASS_OPTIONS;

    static {
        Method method = null;
        Object options = null;
        try {
            Class<?> optionClass = Class.forName(
                "java.lang.invoke.MethodHandles$Lookup$ClassOption"
            );
            options = Array.newInstance(optionClass, 0);
            method = MethodHandles.Lookup.class.getMethod(
                "defineHiddenClass",
                byte[].class,
                boolean.class,
                options.getClass()
            );
        } catch (ClassNotFoundException | NoSuchMethodException ignored) {
            // Java 8/11: fall back to EphemeralLoader.defineClass.
        }
        DEFINE_HIDDEN_METHOD = method;
        EMPTY_CLASS_OPTIONS = options;
    }

    /**
     * Defines an ephemeral class implementing {@link Operator}: uses {@code Lookup.defineHiddenClass}
     * on Java 17/21/25 and falls back to an ephemeral child {@link ClassLoader} on Java 8/11.
     */
    private static Class<?> defineEphemeralClass(byte[] bytes) throws Exception {
        if (DEFINE_HIDDEN_METHOD != null) {
            MethodHandles.Lookup lookup = MethodHandles.lookup();
            MethodHandles.Lookup hidden = (MethodHandles.Lookup) DEFINE_HIDDEN_METHOD.invoke(
                lookup,
                bytes,
                Boolean.TRUE,
                EMPTY_CLASS_OPTIONS
            );
            return hidden.lookupClass();
        }
        EphemeralLoader loader = new EphemeralLoader();
        return loader.define("Test$HiddenTemplate", bytes);
    }

    public static long stressConcurrentChaInvalidation(byte[] hiddenBytes) throws Exception {
        BaseOp base = new BaseOp();
        // Warm up with monomorphic BaseOp so Tier-1/Tier-2 CHA devirtualizes BaseOp.apply.
        long warmup = 0;
        for (int i = 0; i < 64; i++) {
            warmup += runHotLoop(base, 200);
        }

        final AtomicBoolean stop = new AtomicBoolean(false);
        final AtomicInteger errors = new AtomicInteger(0);
        final CountDownLatch started = new CountDownLatch(2);
        final long[] results = new long[2];

        Thread runner = new Thread(() -> {
            started.countDown();
            long acc = 0;
            for (int r = 0; r < 120; r++) {
                BaseOp target = (r >= 40) ? new OverrideOp() : base;
                long v = runHotLoop(target, 200);
                long expected = (r >= 40) ? expectedOverride(200) : expectedBase(200);
                if (v != expected) {
                    errors.incrementAndGet();
                }
                acc += v;
            }
            results[0] = acc;
            stop.set(true);
        });

        // Concurrently define hidden/ephemeral classes implementing Operator while hot loops execute.
        Thread definer = new Thread(() -> {
            started.countDown();
            long acc = 0;
            int count = 0;
            while (!stop.get() && count < 32) {
                try {
                    Class<?> cls = defineEphemeralClass(hiddenBytes);
                    Operator op = (Operator) cls.getDeclaredConstructor().newInstance();
                    if (op.apply(10) != 91) {
                        errors.incrementAndGet();
                    }
                    acc += op.apply(count);
                    count++;
                } catch (Throwable t) {
                    errors.incrementAndGet();
                    break;
                }
            }
            results[1] = acc;
        });

        runner.start();
        definer.start();
        started.await();
        runner.join();
        definer.join();

        if (errors.get() != 0) {
            throw new AssertionError("CHA stress recorded " + errors.get() + " mismatches");
        }
        return warmup + results[0] + results[1];
    }

    public static final class HiddenTemplate implements Operator {
        public HiddenTemplate() {}

        @Override
        public long apply(long x) {
            return x * 9 + 1;
        }
    }

    private static long expectedBase(int n) {
        long acc = 0;
        for (int i = 0; i < n; i++) {
            acc += i * 3L + 1L;
        }
        return acc;
    }

    private static long expectedOverride(int n) {
        long acc = 0;
        for (int i = 0; i < n; i++) {
            acc += i * 5L + 7L;
        }
        return acc;
    }

    static final class EphemeralLoader extends ClassLoader {
        EphemeralLoader() {
            super(Test.class.getClassLoader());
        }

        Class<?> define(String name, byte[] bytes) {
            return defineClass(name, bytes, 0, bytes.length);
        }
    }

    public static WeakReference<Class<?>> runEphemeralHiddenAndClassLoaderRound(
        byte[] hiddenBytes,
        int round
    ) throws Exception {
        Class<?> ephemeralClass = defineEphemeralClass(hiddenBytes);
        Operator op = (Operator) ephemeralClass.getDeclaredConstructor().newInstance();
        long sum = 0;
        for (int i = 0; i < 64; i++) {
            sum += op.apply(i + round);
        }
        if (sum == 0) {
            throw new AssertionError("unexpected zero sum");
        }
        // Exercise String.intern() churn with ephemeral strings
        String ephemeral = new StringBuilder("ephemeral-intern-round-").append(round).toString().intern();
        if (ephemeral.isEmpty()) {
            throw new AssertionError("empty interned string");
        }
        return new WeakReference<>(ephemeralClass);
    }
}
