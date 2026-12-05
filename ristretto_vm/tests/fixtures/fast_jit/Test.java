public final class Test {
    private static final Object[] ROOTS = new Object[256];
    private static volatile long VOLATILE_STATIC = 0L;

    private static final class Node {
        final int value;
        final Node next;
        volatile int vol;

        Node(int value, Node next) {
            this.value = value;
            this.next = next;
            this.vol = value ^ 0x55;
        }

        int readVolatile() {
            return this.vol;
        }

        void writeVolatile(int v) {
            this.vol = v;
        }
    }

    private static final class Box {
        Node head;

        int checkAndSum(int expected) {
            if (head == null) {
                throw new IllegalStateException("empty box");
            }
            int sum = 0;
            for (Node p = head; p != null; p = p.next) {
                sum += p.value;
            }
            if (sum != expected) {
                throw new AssertionError("bad sum: " + sum);
            }
            return sum;
        }
    }

    private static int helperThrowIfNeg(int x) {
        if (x < 0) {
            throw new IllegalArgumentException("neg");
        }
        return x * 3 + 1;
    }

    private static int outerHelper(Box b, int x) {
        if (x == -99) {
            return b.checkAndSum(0);
        }
        return helperThrowIfNeg(x);
    }

    public static long runTlabAndShadowFrameStress() {
        long total = 0;
        for (int iter = 0; iter < 4000; iter++) {
            int mark = iter & 63;
            Node head = null;
            for (int n = 0; n < 16; n++) {
                head = new Node(mark + n, head);
            }
            byte[] payload = new byte[256];
            payload[0] = (byte) mark;
            payload[255] = (byte) mark;
            ROOTS[iter & 255] = head;
            ROOTS[(iter + 1) & 255] = payload;

            Box box = new Box();
            box.head = head;
            int sum = box.checkAndSum(16 * mark + 120);
            head.writeVolatile(sum);
            VOLATILE_STATIC = head.readVolatile();
            if (VOLATILE_STATIC != sum) {
                throw new AssertionError("volatile mismatch");
            }
            byte[] check = (byte[]) ROOTS[(iter + 1) & 255];
            if (check[0] != (byte) mark || check[255] != (byte) mark) {
                throw new AssertionError("byte array corruption");
            }
            total += sum;
        }
        return total;
    }

    public static int runInlinedExceptionPropagation() {
        int caught = 0;
        Box empty = new Box();
        for (int i = 0; i < 64; i++) {
            Node anchor = new Node(i, null);
            try {
                outerHelper(empty, -1);
            } catch (IllegalArgumentException e) {
                if (anchor.value == i) {
                    caught += 1;
                }
            }
            try {
                outerHelper(empty, -99);
            } catch (IllegalStateException e) {
                if (anchor.value == i) {
                    caught += 10;
                }
            }
            try {
                Box nullBox = null;
                nullBox.checkAndSum(0);
            } catch (NullPointerException e) {
                if (anchor.value == i) {
                    caught += 100;
                }
            }
        }
        return caught;
    }

    public static int runArrayStoreChecks() {
        String[] strings = new String[4];
        Object[] asObjects = strings;
        int caught = 0;
        for (int i = 0; i < 32; i++) {
            asObjects[0] = "ok";
            asObjects[1] = null;
            try {
                asObjects[2] = new Node(i, null);
            } catch (ArrayStoreException e) {
                caught++;
            }
        }
        if (!"ok".equals(strings[0]) || strings[1] != null) {
            throw new AssertionError("array contents corrupted");
        }
        return caught;
    }

    public static int runFloatDoubleRemainder() {
        int ok = 0;
        for (int i = 0; i < 64; i++) {
            float fa = 5.0f;
            float finf = Float.POSITIVE_INFINITY;
            if (fa % finf != 5.0f) {
                throw new AssertionError("frem finite % +Inf failed: " + (fa % finf));
            }
            float fn = -5.0f;
            if (fn % Float.NEGATIVE_INFINITY != -5.0f) {
                throw new AssertionError("frem neg % -Inf failed");
            }
            double da = 5.0;
            if (da % Double.POSITIVE_INFINITY != 5.0) {
                throw new AssertionError("drem finite % +Inf failed");
            }
            double negZero = -0.0 % Double.POSITIVE_INFINITY;
            if (Double.doubleToRawLongBits(negZero) != Double.doubleToRawLongBits(-0.0)) {
                throw new AssertionError("drem -0.0 sign lost");
            }
            double big = 1.0e30;
            double bigRem = big % 3.0;
            // 10^30 == 1 (mod 3), exact IEEE-754 double value is 1000000000000000019884624838656.0
            // 1000000000000000019884624838656 mod 3 == 1
            if (bigRem != 1.0) {
                throw new AssertionError("drem 1e30 % 3.0 failed: " + bigRem);
            }
            double zeroRem = 5.0 % 0.0;
            if (!Double.isNaN(zeroRem)) {
                throw new AssertionError("drem % 0.0 must be NaN");
            }
            ok++;
        }
        return ok;
    }

    // Non-final base class so virtual dispatch goes through CallIc (not compile-time inlined).
    static class DispatchBase {
        int compute(int x) {
            return x + 1;
        }

        int throwChain(int depth) {
            return directMid(depth);
        }

        int directMid(int depth) {
            if (depth > 0) {
                return directMid(depth - 1);
            }
            return inlinedLeaf(null);
        }

        String walkChain(int depth) {
            return walkMid(depth);
        }

        String walkMid(int depth) {
            if (depth > 0) {
                return walkMid(depth - 1);
            }
            return inlinedWalkerLeaf();
        }
    }

    static final class SubA extends DispatchBase {
        @Override
        int compute(int x) {
            return x * 3 + 7;
        }
    }

    static final class SubB extends DispatchBase {
        @Override
        int compute(int x) {
            return x * 5 + 11;
        }
    }

    private static int inlinedLeaf(Box b) {
        return b.checkAndSum(0);
    }

    private static String inlinedWalkerLeaf() {
        return StackWalker.getInstance().walk(stream -> {
            StringBuilder sb = new StringBuilder();
            stream
                .filter(frame -> frame.getClassName().startsWith("Test"))
                .limit(6)
                .forEach(frame -> {
                    if (sb.length() > 0) {
                        sb.append(',');
                    }
                    sb.append(frame.getMethodName());
                });
            return sb.toString();
        });
    }

    public static String runDirectAndInlinedStackTrace() {
        DispatchBase target = new DispatchBase();
        // Warm up direct CallIc and JIT compilation before throwing.
        int sink = 0;
        for (int i = 0; i < 32; i++) {
            sink += target.compute(i);
        }
        if (sink == 0) {
            throw new AssertionError("unreachable");
        }
        for (int i = 0; i < 20; i++) {
            try {
                target.throwChain(2);
                throw new AssertionError("expected NullPointerException");
            } catch (NullPointerException e) {
                if (i == 19) {
                    StackTraceElement[] trace = e.getStackTrace();
                    StringBuilder sb = new StringBuilder();
                    int limit = Math.min(trace.length, 6);
                    for (int j = 0; j < limit; j++) {
                        if (trace[j].getLineNumber() <= 0) {
                            throw new AssertionError("missing line number on frame " + trace[j]);
                        }
                        if (j > 0) {
                            sb.append(',');
                        }
                        sb.append(trace[j].getMethodName());
                    }
                    return sb.toString();
                }
            }
        }
        throw new AssertionError("unreachable");
    }

    public static String runStackWalkerFromDirectAndInlinedJit() {
        DispatchBase target = new DispatchBase();
        String last = "";
        for (int i = 0; i < 20; i++) {
            last = target.walkChain(2);
        }
        return last;
    }

    private static int callPolymorphic(DispatchBase d, int x) {
        return d.compute(x);
    }

    public static int runConcurrentPolymorphicCallIc() throws Exception {
        final DispatchBase a = new SubA();
        final DispatchBase b = new SubB();
        final int[] errors = new int[1];
        Thread[] threads = new Thread[4];
        for (int t = 0; t < threads.length; t++) {
            final int tid = t;
            threads[t] = new Thread(() -> {
                DispatchBase mine = (tid % 2 == 0) ? a : b;
                for (int i = 0; i < 2000; i++) {
                    int got = callPolymorphic(mine, i);
                    int expected = (tid % 2 == 0) ? (i * 3 + 7) : (i * 5 + 11);
                    if (got != expected) {
                        synchronized (errors) {
                            errors[0]++;
                        }
                        return;
                    }
                }
            });
            threads[t].start();
        }
        for (Thread th : threads) {
            th.join();
        }
        return errors[0];
    }

    public static int simpleNoLoop(int x) {
        return x * 2 + 3;
    }

    public static int runHostErrorThroughFinally() {
        int marker = 0;
        try {
            System.exit(42);
            marker = 1;
        } finally {
            if (marker == 999) {
                throw new AssertionError("unreachable");
            }
        }
        return marker;
    }
}
