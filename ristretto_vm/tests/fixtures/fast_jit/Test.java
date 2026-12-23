import java.lang.invoke.MethodHandles;
import java.lang.invoke.VarHandle;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.CyclicBarrier;

public final class Test {
    private static final Object[] ROOTS = new Object[256];
    private static volatile long VOLATILE_STATIC = 0L;
    private static volatile int DEKKER_X = 0;
    private static volatile int DEKKER_Y = 0;
    private static volatile Object DEKKER_RX = null;
    private static volatile Object DEKKER_RY = null;
    private static volatile int STATIC_CAS_INT = 0;
    private static volatile long STATIC_CAS_LONG = 0L;
    private static volatile Node HOT_STATIC_VOL_REF = null;
    private static Node HOT_STATIC_PLAIN_REF = null;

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

    // -----------------------------------------------------------------------
    // Polymorphic Inline Cache (PIC) fixtures: bimorphic, 4-way, megamorphic,
    // wide-arg, invokevirtual, invokeinterface, and null receiver NPE.
    // -----------------------------------------------------------------------

    interface PolyOp {
        int apply(int x);
        int applyWide(int a, int b, int c, int d);
    }

    static abstract class PolyBase implements PolyOp {
        abstract int calc(int x);
        abstract int calcWide(int a, int b, int c, int d);

        @Override
        public int apply(int x) {
            return calc(x);
        }

        @Override
        public int applyWide(int a, int b, int c, int d) {
            return calcWide(a, b, c, d);
        }
    }

    static final class Poly1 extends PolyBase {
        @Override int calc(int x) { return x + 1; }
        @Override int calcWide(int a, int b, int c, int d) { return a + b + c + d + 1; }
    }

    static final class Poly2 extends PolyBase {
        @Override int calc(int x) { return x + 2; }
        @Override int calcWide(int a, int b, int c, int d) { return a + b + c + d + 2; }
    }

    static final class Poly3 extends PolyBase {
        @Override int calc(int x) { return x + 3; }
        @Override int calcWide(int a, int b, int c, int d) { return a + b + c + d + 3; }
    }

    static final class Poly4 extends PolyBase {
        @Override int calc(int x) { return x + 4; }
        @Override int calcWide(int a, int b, int c, int d) { return a + b + c + d + 4; }
    }

    static final class Poly5 extends PolyBase {
        @Override int calc(int x) { return x + 5; }
        @Override int calcWide(int a, int b, int c, int d) { return a + b + c + d + 5; }
    }

    private static int dispatchVirt4(PolyBase p, int x) { return p.calc(x); }
    private static int dispatchVirt4Wide(PolyBase p, int a, int b, int c, int d) { return p.calcWide(a, b, c, d); }
    private static int dispatchIface4(PolyOp p, int x) { return p.apply(x); }
    private static int dispatchIface4Wide(PolyOp p, int a, int b, int c, int d) { return p.applyWide(a, b, c, d); }
    private static int dispatchVirtMega(PolyBase p, int x) { return p.calc(x); }
    private static int dispatchIfaceMega(PolyOp p, int x) { return p.apply(x); }

    public static int runPolymorphicVirtualAndInterface() {
        PolyBase[] four = new PolyBase[] { new Poly1(), new Poly2(), new Poly3(), new Poly4() };
        PolyBase[] five = new PolyBase[] { new Poly1(), new Poly2(), new Poly3(), new Poly4(), new Poly5() };

        int sum = 0;
        for (int iter = 0; iter < 64; iter++) {
            PolyBase p = four[iter & 3];
            int k = (iter & 3) + 1;
            int v1 = dispatchVirt4(p, iter);
            if (v1 != iter + k) throw new AssertionError("virt4 mismatch: " + v1);
            int v2 = dispatchVirt4Wide(p, iter, 1, 2, 3);
            if (v2 != iter + 6 + k) throw new AssertionError("virt4Wide mismatch: " + v2);
            int i1 = dispatchIface4(p, iter);
            if (i1 != iter + k) throw new AssertionError("iface4 mismatch: " + i1);
            int i2 = dispatchIface4Wide(p, iter, 1, 2, 3);
            if (i2 != iter + 6 + k) throw new AssertionError("iface4Wide mismatch: " + i2);
            sum += v1;
        }

        // Megamorphic (5 types) virtual & interface dispatch.
        for (int iter = 0; iter < 50; iter++) {
            PolyBase p = five[iter % 5];
            int k = (iter % 5) + 1;
            if (dispatchVirtMega(p, iter) != iter + k) throw new AssertionError("virtMega mismatch");
            if (dispatchIfaceMega(p, iter) != iter + k) throw new AssertionError("ifaceMega mismatch");
        }

        // Null receiver NPE on warmed PIC sites (virtual, wide virtual, interface, megamorphic).
        int npeCount = 0;
        try { dispatchVirt4(null, 1); } catch (NullPointerException e) { npeCount++; }
        try { dispatchVirt4Wide(null, 1, 2, 3, 4); } catch (NullPointerException e) { npeCount++; }
        try { dispatchIface4(null, 1); } catch (NullPointerException e) { npeCount++; }
        try { dispatchIface4Wide(null, 1, 2, 3, 4); } catch (NullPointerException e) { npeCount++; }
        try { dispatchVirtMega(null, 1); } catch (NullPointerException e) { npeCount++; }
        try { dispatchIfaceMega(null, 1); } catch (NullPointerException e) { npeCount++; }
        if (npeCount != 6) {
            throw new AssertionError("expected 6 NPEs, got " + npeCount);
        }
        return sum;
    }

    // -----------------------------------------------------------------------
    // invokedynamic fixtures: lambdas (zero-capture & capturing), method refs,
    // and Java 9+ StringConcatFactory.
    // -----------------------------------------------------------------------

    @FunctionalInterface
    interface IntOp {
        int apply(int x);
    }

    private static int staticTriple(int x) {
        return x * 3;
    }

    public static String runInvokedynamicLambdasAndConcat() {
        int total = 0;
        // Zero-capture lambda (ConstantCallSite CONSTANT_VALUE fast path).
        for (int i = 0; i < 64; i++) {
            IntOp doubleOp = x -> x * 2 + 1;
            total += doubleOp.apply(i);
        }
        // Static method reference.
        IntOp refOp = Test::staticTriple;
        total += refOp.apply(10);

        // Capturing lambda (int + String captures).
        int base = 7;
        String tag = "indy";
        java.util.function.Function<Integer, String> fmt = n -> tag + ":" + (base + n);
        String formatted = fmt.apply(5);
        if (!"indy:12".equals(formatted)) {
            throw new AssertionError("capturing lambda mismatch: " + formatted);
        }

        // Exception thrown inside a lambda body caught by JIT caller.
        int caught = 0;
        IntOp throwing = x -> {
            if (x < 0) throw new IllegalArgumentException("neg:" + x);
            return x;
        };
        try {
            throwing.apply(-3);
        } catch (IllegalArgumentException e) {
            if ("neg:-3".equals(e.getMessage())) {
                caught = 1;
            }
        }
        if (caught != 1) {
            throw new AssertionError("lambda exception not caught");
        }

        // StringConcatFactory multi-arg concatenation.
        return "total=" + total + ",fmt=" + formatted + ",ok=" + true;
    }

    // -----------------------------------------------------------------------
    // synchronized fixtures: ACC_SYNCHRONIZED instance/static, monitorenter/exit,
    // re-entrancy, null NPE, exception unwind, contention, and wait/notify.
    // -----------------------------------------------------------------------

    static final class SyncCounter {
        int count;
        static int staticCount;

        synchronized int incAndGet() {
            if (!Thread.holdsLock(this)) {
                throw new AssertionError("Thread.holdsLock(this) false inside synchronized method");
            }
            return innerInc();
        }

        private synchronized int innerInc() {
            count++;
            return count;
        }

        synchronized void throwInside() {
            count += 100;
            throw new IllegalStateException("boom");
        }

        static synchronized int incStaticAndGet() {
            if (!Thread.holdsLock(SyncCounter.class)) {
                throw new AssertionError("Thread.holdsLock(class) false inside static synchronized");
            }
            synchronized (SyncCounter.class) {
                staticCount++;
                return staticCount;
            }
        }

        static synchronized void throwStaticInside() {
            staticCount += 100;
            throw new IllegalStateException("static-boom");
        }
    }

    public static int runSynchronizedMethodsAndBlocks() {
        SyncCounter.staticCount = 0;
        SyncCounter c = new SyncCounter();
        for (int i = 0; i < 64; i++) {
            c.incAndGet();
            SyncCounter.incStaticAndGet();
        }
        if (Thread.holdsLock(c) || Thread.holdsLock(SyncCounter.class)) {
            throw new AssertionError("lock leaked after synchronized method return");
        }

        // Exception unwind in instance & static synchronized methods must release monitors.
        int caught = 0;
        try {
            c.throwInside();
        } catch (IllegalStateException e) {
            caught++;
        }
        if (Thread.holdsLock(c)) {
            throw new AssertionError("instance lock leaked after exception");
        }
        try {
            SyncCounter.throwStaticInside();
        } catch (IllegalStateException e) {
            caught++;
        }
        if (Thread.holdsLock(SyncCounter.class)) {
            throw new AssertionError("static lock leaked after exception");
        }

        // Explicit synchronized blocks (nested re-entrancy + exception unwind + null NPE).
        Object lock = new Object();
        int blockSum = 0;
        for (int i = 0; i < 32; i++) {
            synchronized (lock) {
                synchronized (lock) {
                    if (!Thread.holdsLock(lock)) {
                        throw new AssertionError("holdsLock false inside synchronized block");
                    }
                    blockSum++;
                }
            }
        }
        if (Thread.holdsLock(lock)) {
            throw new AssertionError("block lock leaked after return");
        }
        try {
            synchronized (lock) {
                throw new RuntimeException("block-boom");
            }
        } catch (RuntimeException e) {
            caught++;
        }
        if (Thread.holdsLock(lock)) {
            throw new AssertionError("block lock leaked after exception");
        }
        Object nullLock = null;
        try {
            synchronized (nullLock) {
                blockSum += 999;
            }
        } catch (NullPointerException e) {
            caught++;
        }
        if (caught != 4) {
            throw new AssertionError("expected 4 exceptions, got " + caught);
        }
        return c.count + SyncCounter.staticCount + blockSum;
    }

    public static int runSynchronizedContentionStress() throws Exception {
        SyncCounter.staticCount = 0;
        final SyncCounter counter = new SyncCounter();
        final Object blockLock = new Object();
        final int[] blockCount = new int[1];

        Thread[] threads = new Thread[4];
        for (int t = 0; t < threads.length; t++) {
            threads[t] = new Thread(() -> {
                for (int i = 0; i < 500; i++) {
                    counter.incAndGet();
                    SyncCounter.incStaticAndGet();
                    synchronized (blockLock) {
                        blockCount[0]++;
                    }
                }
            });
            threads[t].start();
        }
        for (Thread th : threads) {
            th.join();
        }
        if (counter.count != 2000 || SyncCounter.staticCount != 2000 || blockCount[0] != 2000) {
            throw new AssertionError(
                "lost updates: inst=" + counter.count
                    + " static=" + SyncCounter.staticCount
                    + " block=" + blockCount[0]
            );
        }
        return counter.count + SyncCounter.staticCount + blockCount[0];
    }

    static final class SyncMailbox {
        private int value;
        private boolean hasValue;

        synchronized void put(int v) throws InterruptedException {
            while (hasValue) {
                wait();
            }
            value = v;
            hasValue = true;
            notifyAll();
        }

        synchronized int take() throws InterruptedException {
            while (!hasValue) {
                wait();
            }
            int v = value;
            hasValue = false;
            notifyAll();
            return v;
        }
    }

    public static int runSynchronizedWaitNotify() throws Exception {
        final SyncMailbox box = new SyncMailbox();
        final int[] consumedSum = new int[1];
        final Throwable[] failure = new Throwable[1];

        Thread producer = new Thread(() -> {
            try {
                for (int i = 1; i <= 20; i++) {
                    box.put(i);
                }
            } catch (Throwable t) {
                failure[0] = t;
            }
        });
        Thread consumer = new Thread(() -> {
            try {
                int s = 0;
                for (int i = 1; i <= 20; i++) {
                    s += box.take();
                }
                consumedSum[0] = s;
            } catch (Throwable t) {
                failure[0] = t;
            }
        });
        consumer.start();
        producer.start();
        producer.join();
        consumer.join();
        if (failure[0] != null) {
            throw new AssertionError("wait/notify failure", failure[0]);
        }

        // Also test wait/notify inside explicit synchronized (obj) block.
        final Object gate = new Object();
        final boolean[] ready = new boolean[1];
        Thread notifier = new Thread(() -> {
            synchronized (gate) {
                ready[0] = true;
                gate.notify();
            }
        });
        synchronized (gate) {
            notifier.start();
            while (!ready[0]) {
                gate.wait();
            }
        }
        notifier.join();
        return consumedSum[0];
    }

    private static int dekkerThread1Int() {
        DEKKER_X = 1;
        return DEKKER_Y;
    }

    private static int dekkerThread2Int() {
        DEKKER_Y = 1;
        return DEKKER_X;
    }

    private static Object dekkerThread1Ref(Object marker) {
        DEKKER_RX = marker;
        return DEKKER_RY;
    }

    private static Object dekkerThread2Ref(Object marker) {
        DEKKER_RY = marker;
        return DEKKER_RX;
    }

    private static void putStaticCasInt(int v) {
        STATIC_CAS_INT = v;
    }

    private static int getStaticCasInt() {
        return STATIC_CAS_INT;
    }

    private static void putStaticCasLong(long v) {
        STATIC_CAS_LONG = v;
    }

    private static long getStaticCasLong() {
        return STATIC_CAS_LONG;
    }

    public static int runStaticVolatileDekkerAndVarHandleCas() throws Exception {
        final Object marker = new Object();
        // Warm up JIT for all static volatile helpers.
        for (int i = 0; i < 64; i++) {
            dekkerThread1Int();
            dekkerThread2Int();
            dekkerThread1Ref(marker);
            dekkerThread2Ref(marker);
            putStaticCasInt(i);
            getStaticCasInt();
            putStaticCasLong(i);
            getStaticCasLong();
        }

        // 1. Dekker / Store-Buffering on static volatile int & Object.
        final int rounds = 1000;
        final int[] r1 = new int[1];
        final int[] r2 = new int[1];
        final Object[] o1 = new Object[1];
        final Object[] o2 = new Object[1];
        final CyclicBarrier start = new CyclicBarrier(2);
        final CyclicBarrier end = new CyclicBarrier(2);
        final Throwable[] failure = new Throwable[1];

        Thread t1 = new Thread(() -> {
            try {
                for (int i = 0; i < rounds; i++) {
                    start.await();
                    r1[0] = dekkerThread1Int();
                    end.await();
                    start.await();
                    o1[0] = dekkerThread1Ref(marker);
                    end.await();
                }
            } catch (Throwable t) {
                synchronized (failure) {
                    if (failure[0] == null) {
                        failure[0] = t;
                    }
                }
                start.reset();
                end.reset();
            }
        });
        Thread t2 = new Thread(() -> {
            try {
                for (int i = 0; i < rounds; i++) {
                    DEKKER_X = 0;
                    DEKKER_Y = 0;
                    start.await();
                    r2[0] = dekkerThread2Int();
                    end.await();
                    if (r1[0] == 0 && r2[0] == 0) {
                        throw new AssertionError("static volatile int Dekker violated at round " + i);
                    }
                    DEKKER_RX = null;
                    DEKKER_RY = null;
                    start.await();
                    o2[0] = dekkerThread2Ref(marker);
                    end.await();
                    if (o1[0] == null && o2[0] == null) {
                        throw new AssertionError("static volatile Object Dekker violated at round " + i);
                    }
                }
            } catch (Throwable t) {
                synchronized (failure) {
                    if (failure[0] == null) {
                        failure[0] = t;
                    }
                }
                start.reset();
                end.reset();
            }
        });
        t1.start();
        t2.start();
        t1.join();
        t2.join();
        if (failure[0] != null) {
            throw new AssertionError("Dekker test failed", failure[0]);
        }

        // 2. Static VarHandle CAS vs lock-free JIT putstatic/getstatic coherence.
        VarHandle vhInt = MethodHandles.lookup()
            .findStaticVarHandle(Test.class, "STATIC_CAS_INT", int.class);
        VarHandle vhLong = MethodHandles.lookup()
            .findStaticVarHandle(Test.class, "STATIC_CAS_LONG", long.class);
        for (int i = 0; i < 200; i++) {
            int expected = i * 7 + 3;
            putStaticCasInt(expected);
            if (!vhInt.compareAndSet(expected, expected + 1)) {
                throw new AssertionError("VarHandle int CAS missed JIT putstatic value " + expected);
            }
            if (getStaticCasInt() != expected + 1) {
                throw new AssertionError("JIT getstatic missed VarHandle int CAS value");
            }
            long expectedL = ((long) i << 33) | 0x1234_5678L;
            putStaticCasLong(expectedL);
            if (!vhLong.compareAndSet(expectedL, expectedL + 1L)) {
                throw new AssertionError("VarHandle long CAS missed JIT putstatic value");
            }
            if (getStaticCasLong() != expectedL + 1L) {
                throw new AssertionError("JIT getstatic missed VarHandle long CAS value");
            }
        }
        return rounds;
    }

    private static void publishStaticRefs(int seed) {
        Node n = new Node(seed, new Node(seed + 1, null));
        HOT_STATIC_VOL_REF = n;
        HOT_STATIC_PLAIN_REF = n;
    }

    private static int readStaticRefsCheck() {
        Node a = HOT_STATIC_VOL_REF;
        Node b = HOT_STATIC_PLAIN_REF;
        int sum = 0;
        if (a != null) {
            Node next = a.next;
            if (next == null || next.value != a.value + 1) {
                throw new AssertionError("corrupted HOT_STATIC_VOL_REF node");
            }
            sum += a.value;
        }
        if (b != null) {
            Node next = b.next;
            if (next == null || next.value != b.value + 1) {
                throw new AssertionError("corrupted HOT_STATIC_PLAIN_REF node");
            }
            sum += b.value;
        }
        return sum;
    }

    public static int runConcurrentStaticRefGetPutWithGc() throws Exception {
        for (int i = 0; i < 64; i++) {
            publishStaticRefs(i);
            readStaticRefsCheck();
        }
        final Throwable[] failure = new Throwable[1];
        final CountDownLatch done = new CountDownLatch(2);
        Thread writer = new Thread(() -> {
            try {
                for (int i = 0; i < 2000; i++) {
                    publishStaticRefs(i);
                }
            } catch (Throwable t) {
                failure[0] = t;
            } finally {
                done.countDown();
            }
        });
        Thread reader = new Thread(() -> {
            try {
                for (int i = 0; i < 2000; i++) {
                    readStaticRefsCheck();
                }
            } catch (Throwable t) {
                failure[0] = t;
            } finally {
                done.countDown();
            }
        });
        Thread gcThread = new Thread(() -> {
            try {
                while (done.getCount() > 0) {
                    System.gc();
                    Thread.yield();
                }
            } catch (Throwable t) {
                failure[0] = t;
            }
        });
        writer.start();
        reader.start();
        gcThread.start();
        writer.join();
        reader.join();
        gcThread.join();
        HOT_STATIC_VOL_REF = null;
        HOT_STATIC_PLAIN_REF = null;
        if (failure[0] != null) {
            throw new AssertionError("concurrent static ref + GC stress failed", failure[0]);
        }
        return 1;
    }

    // --- Soundness regression tests ---

    static class TryCatchBox {
        int value;
        TryCatchBox(int value) {
            this.value = value;
        }
    }

    static int tryCatchMergeNullCheck(TryCatchBox box, boolean throwEarly) {
        int acc = 0;
        try {
            if (throwEarly) {
                throw new IllegalStateException("early");
            }
            // Proves `box != null` only on the non-throwing path inside `try`.
            acc = box.value;
        } catch (IllegalStateException ignored) {
            acc = -1;
        }
        // Reachable from BOTH normal try-exit AND catch handler: must still null-check `box`!
        return acc + box.value;
    }

    public static int runTryCatchMergeNullCheckRegression() {
        int ok = tryCatchMergeNullCheck(new TryCatchBox(5), false);
        if (ok != 10) {
            throw new AssertionError("expected 10, got " + ok);
        }
        try {
            tryCatchMergeNullCheck(null, true);
            throw new AssertionError("expected NullPointerException after catch merge");
        } catch (NullPointerException expected) {
            return 1;
        }
    }

    static class InitFinalPeek {
        final int x;
        final int sum;

        int peek() {
            return this.x;
        }

        InitFinalPeek() {
            int before = peek();
            this.x = 42;
            int after = peek();
            this.sum = before * 1000 + after;
        }
    }

    public static int runInitInlinedGetterFinalFieldRegression() {
        int total = 0;
        for (int i = 0; i < 64; i++) {
            InitFinalPeek p = new InitFinalPeek();
            if (p.sum != 42) {
                throw new AssertionError("expected 42, got " + p.sum);
            }
            total += p.sum;
        }
        return total;
    }

    static class SyncChaBase {
        int val() {
            return 1;
        }
    }

    static class SyncChaSub extends SyncChaBase {
        @Override
        int val() {
            return 100;
        }
    }

    static synchronized int syncChaDoubleCall(SyncChaBase obj) {
        // Synchronized caller forces `!used_cha_flag` (`CallIc::INLINED` fallback merges into
        // `inline_done_block`); invalidating CHA must not elide the second call's CHA guard!
        return obj.val() + obj.val();
    }

    public static int runSynchronizedChaFallbackRegression() {
        SyncChaBase base = new SyncChaBase();
        int before = 0;
        for (int i = 0; i < 128; i++) {
            before = syncChaDoubleCall(base);
        }
        if (before != 2) {
            throw new AssertionError("expected 2 before Sub load, got " + before);
        }
        SyncChaBase sub = new SyncChaSub();
        int after = syncChaDoubleCall(sub);
        if (after != 200) {
            throw new AssertionError("expected 200 after Sub load, got " + after);
        }
        return after;
    }

    static int recurseUnlimited(int n) {
        return recurseUnlimited(n + 1) + 1;
    }

    static int leafCatchStackOverflow() {
        try {
            return recurseUnlimited(0);
        } catch (StackOverflowError expected) {
            return 77;
        }
    }

    public static int runLeafCatchStackOverflowRegression() {
        return leafCatchStackOverflow();
    }
}
