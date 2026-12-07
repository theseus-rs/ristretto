/** Shared Java 8 bytecode. All runtimes execute identical escaping allocations.
 * Results measure the entire runtime, including execution and instrumentation.
 */
public final class GcBench {
    private static final int SLOTS = 2048;
    private static final Object[] roots = new Object[SLOTS];
    private static final int[] marks = new int[SLOTS];
    private static volatile long sink;

    // Multi-thread workload state (allocated only for workload == 5).
    private static final int MT_HELPERS = 3;
    private static final int MT_SHARED_SLOTS = 256;
    private static SharedSlot[] mtShared;
    private static volatile boolean mtRunning;
    private static volatile Throwable mtError;
    private static final Object mtStartLock = new Object();
    private static int mtStartedCount;

    // Fragmentation workload state (~20.5 MiB / ~32% live set on 64 MiB heap;
    // allocated only for workload == 6 so core workloads keep zero extra footprint).
    private static final int FRAG_LONG_SLOTS = 8192;
    private static final int FRAG_SMALL_SLOTS = 16384;
    private static final int FRAG_DENSE_SLOTS = 32;
    private static final int FRAG_DENSE_STRIDE = 32;
    private static byte[][] fragLong;
    private static int[] fragLongMarks;
    private static byte[][] fragSmall;
    private static int[] fragSmallMarks;

    private static final class Node {
        final int value;
        final Node next;
        Node(int value, Node next) { this.value = value; this.next = next; }
    }

    private static final class SharedSlot {
        volatile Node head;
    }

    // Exact microseconds to 1024, then 64 bins per doubling; constant memory.
    private static final class Histogram {
        final long[] counts = new long[4096];
        long maxNs;
        void record(long ns) {
            if (ns < 0) throw new AssertionError("negative duration");
            if (ns > maxNs) maxNs = ns;
            long us = ns / 1000 + (ns % 1000 == 0 ? 0 : 1);
            int index;
            if (us <= 1024) index = (int) us;
            else {
                int exponent = 63 - Long.numberOfLeadingZeros(us);
                long width = 1L << (exponent - 6);
                long delta = us - (1L << exponent);
                index = 1024 + (exponent - 10) * 64 + (int) ((delta + width - 1) / width);
            }
            counts[index]++;
        }
        void print() {
            System.out.print("{\"max_ns\":" + maxNs + ",\"buckets_us\":[");
            boolean first = true;
            for (int i = 0; i < counts.length; i++) if (counts[i] != 0) {
                long upper;
                if (i <= 1024) upper = i;
                else {
                    int relative = i - 1024;
                    int exponent = 10 + relative / 64;
                    upper = (1L << exponent) + (relative % 64) * (1L << (exponent - 6));
                }
                if (!first) System.out.print(",");
                first = false;
                System.out.print("[" + upper + "," + counts[i] + "]");
            }
            System.out.print("]}");
        }
    }

    private static void verifySmallChain(Node head) {
        Node p = head;
        int expected = head.value;
        int count = 0;
        while (p != null) {
            if (p.value != expected) throw new AssertionError("mt chain corruption");
            expected--;
            count++;
            p = p.next;
        }
        if (count != 4) throw new AssertionError("mt chain length corruption");
    }

    private static Thread[] startMtHelpers(final int seed) throws InterruptedException {
        mtShared = new SharedSlot[MT_SHARED_SLOTS];
        for (int i = 0; i < MT_SHARED_SLOTS; i++) mtShared[i] = new SharedSlot();
        mtError = null;
        mtStartedCount = 0;
        mtRunning = true;
        Thread[] helpers = new Thread[MT_HELPERS];
        for (int t = 0; t < MT_HELPERS; t++) {
            final int tid = t + 1;
            Thread thread = new Thread(new Runnable() {
                @Override
                public void run() {
                    byte[][] localBytes = new byte[256][];
                    Node[] localNodes = new Node[256];
                    synchronized (mtStartLock) {
                        mtStartedCount++;
                        mtStartLock.notifyAll();
                    }
                    long seq = 0;
                    try {
                        while (mtRunning) {
                            int mark = (int) seq & 127;
                            int idx = ((int) seq * 17 + seed + tid * 31) & 255;
                            byte[] b = new byte[256];
                            b[0] = (byte) mark;
                            b[255] = (byte) mark;
                            localBytes[idx] = b;
                            Node head = null;
                            for (int k = 0; k < 4; k++) head = new Node(mark + k, head);
                            localNodes[idx] = head;
                            mtShared[idx].head = head;
                            Node peer = mtShared[(idx + 17) & 255].head;
                            if (peer != null) verifySmallChain(peer);
                            byte[] check = localBytes[idx];
                            if (check[0] != (byte) mark || check[255] != (byte) mark) {
                                throw new AssertionError("mt helper array corruption");
                            }
                            seq++;
                        }
                        sink = seq;
                    } catch (Throwable err) {
                        mtError = err;
                    }
                }
            }, "gc-bench-mutator-" + tid);
            thread.setDaemon(true);
            thread.start();
            helpers[t] = thread;
        }
        synchronized (mtStartLock) {
            long deadline = System.nanoTime() + 5_000_000_000L;
            while (mtStartedCount < MT_HELPERS && System.nanoTime() < deadline) {
                mtStartLock.wait(10);
            }
        }
        return helpers;
    }

    private static void stopMtHelpers(Thread[] helpers) throws InterruptedException {
        if (helpers == null) return;
        mtRunning = false;
        for (int i = 0; i < helpers.length; i++) {
            if (helpers[i] != null) helpers[i].join(5000);
        }
        if (mtError != null) {
            throw new AssertionError("multi-thread helper failure", mtError);
        }
    }

    private static Object[] allocateDenseReferenceArray(int mark) {
        Object[] values = new Object[4097];
        if (values[0] != null || values[2048] != null || values[4096] != null) {
            throw new AssertionError("non-null dense defaults");
        }
        Node marker = new Node(mark, null);
        // Write across every 512 B card so selective sparse-card re-zeroing cannot skip cards.
        for (int j = 0; j < values.length; j += FRAG_DENSE_STRIDE) {
            values[j] = marker;
        }
        return values;
    }

    private static int checkDenseReferenceArray(Object[] values, int mark) {
        Node first = (Node) values[0];
        Node mid = (Node) values[2048];
        Node last = (Node) values[4096];
        if (values.length != 4097 || values[1] != null || first == null || mid == null || last == null
            || first != mid || first != last || first.value != mark) {
            throw new AssertionError("dense reference array corruption");
        }
        return first.value + last.value;
    }

    private static void initFragmentation(int seed) {
        fragLong = new byte[FRAG_LONG_SLOTS][];
        fragLongMarks = new int[FRAG_LONG_SLOTS];
        fragSmall = new byte[FRAG_SMALL_SLOTS][];
        fragSmallMarks = new int[FRAG_SMALL_SLOTS];
        // Populate ~16.1 MiB of long-lived 2 KiB buffers.
        for (int i = 0; i < FRAG_LONG_SLOTS; i++) {
            int mark = (i + seed) & 127;
            byte[] buf = new byte[2048];
            buf[0] = (byte) mark;
            buf[2047] = (byte) mark;
            fragLong[i] = buf;
            fragLongMarks[i] = mark;
        }
        // Interleave ~3.25 MiB of sparse 192 B survivors with 2x short-lived garbage to
        // intentionally fragment Immix blocks and lines before warmup/measurement begins.
        long touch = 0;
        for (int i = 0; i < FRAG_SMALL_SLOTS; i++) {
            int mark = (i + seed) & 127;
            byte[] dead1 = new byte[192];
            dead1[0] = (byte) mark;
            byte[] keep = new byte[192];
            keep[0] = (byte) mark;
            keep[191] = (byte) mark;
            byte[] dead2 = new byte[192];
            dead2[191] = (byte) mark;
            touch += dead1[0] + dead2[191];
            fragSmall[i] = keep;
            fragSmallMarks[i] = mark;
        }
        sink = touch;
        // Populate 32 dense 4,097-element reference arrays (~1.1 MiB).
        for (int i = 0; i < FRAG_DENSE_SLOTS; i++) {
            int mark = (i + seed) & 127;
            roots[i] = allocateDenseReferenceArray(mark);
            marks[i] = mark;
        }
    }

    private static int operation(int workload, long sequence, int seed) {
        int mark = (int) sequence & 127;
        int slot = ((int) sequence * 17 + seed) & (SLOTS - 1);
        if (workload == 0) { sink = mark; return mark; }
        if (workload == 2) {
            Node head = null;
            for (int n = 0; n < 16; n++) head = new Node(mark + n, head);
            roots[slot] = head;
            marks[slot] = mark;
            int sum = 0;
            for (Node p = (Node) roots[slot]; p != null; p = p.next) sum += p.value;
            if (sum != 16 * mark + 120) throw new AssertionError("node corruption");
            return sum;
        }
        if (workload == 4) {
            // Bound the retained backing independently of the runtime's reference width.
            slot &= 31;
            Object[] values = new Object[4097];
            if (values[0] != null || values[4096] != null) throw new AssertionError("non-null defaults");
            Node marker = new Node(mark, null);
            values[0] = marker;
            values[4096] = marker;
            roots[slot] = values;
            marks[slot] = mark;
            return checkReferenceArray((Object[]) roots[slot], mark);
        }
        if (workload == 5) {
            byte[] data = new byte[256];
            data[0] = (byte) mark;
            data[255] = (byte) mark;
            roots[slot] = data;
            marks[slot] = mark;
            Node head = null;
            for (int k = 0; k < 4; k++) head = new Node(mark + k, head);
            mtShared[slot & (MT_SHARED_SLOTS - 1)].head = head;
            Node peer = mtShared[(slot + 7) & (MT_SHARED_SLOTS - 1)].head;
            if (peer != null) verifySmallChain(peer);
            byte[] check = (byte[]) roots[slot];
            int sum = check[0] + check[check.length - 1];
            if (sum != 2 * mark) throw new AssertionError("mt array corruption");
            return sum;
        }
        if (workload == 6) {
            int smallIdx = ((int) sequence * 31 + seed) & (FRAG_SMALL_SLOTS - 1);
            byte[] dead1 = new byte[192];
            dead1[0] = (byte) mark;
            byte[] keep = new byte[192];
            keep[0] = (byte) mark;
            keep[191] = (byte) mark;
            byte[] dead2 = new byte[192];
            dead2[191] = (byte) mark;
            sink = dead1[0] + dead2[191];
            fragSmall[smallIdx] = keep;
            fragSmallMarks[smallIdx] = mark;
            if ((sequence & 7L) == 0L) {
                int longIdx = ((int) (sequence >>> 3) * 17 + seed) & (FRAG_LONG_SLOTS - 1);
                byte[] big = new byte[2048];
                big[0] = (byte) mark;
                big[2047] = (byte) mark;
                fragLong[longIdx] = big;
                fragLongMarks[longIdx] = mark;
                byte[] longCheck = fragLong[longIdx];
                if (longCheck[0] != (byte) mark || longCheck[2047] != (byte) mark) {
                    throw new AssertionError("fragmentation long array corruption");
                }
            }
            if ((sequence & 15L) == 0L) {
                int denseSlot = ((int) (sequence >>> 4) + seed) & (FRAG_DENSE_SLOTS - 1);
                Object[] dense = allocateDenseReferenceArray(mark);
                roots[denseSlot] = dense;
                marks[denseSlot] = mark;
                checkDenseReferenceArray((Object[]) roots[denseSlot], mark);
            }
            byte[] check = fragSmall[smallIdx];
            int sum = check[0] + check[check.length - 1];
            if (sum != 2 * mark) throw new AssertionError("fragmentation small array corruption");
            return sum;
        }
        int length = 256;
        if (workload == 3) length = sequence % 4096 == 0 ? 1024 * 1024
            : 32 << (((int) sequence * 31 + seed) & 7);
        byte[] data = new byte[length];
        data[0] = (byte) mark;
        data[length - 1] = (byte) mark;
        roots[slot] = data; // Escapes; old-to-young overwrites exercise barriers.
        marks[slot] = mark;
        byte[] check = (byte[]) roots[slot];
        int sum = check[0] + check[check.length - 1];
        if (sum != 2 * mark) throw new AssertionError("array corruption");
        return sum;
    }

    private static int checkReferenceArray(Object[] values, int mark) {
        Node first = (Node) values[0];
        Node last = (Node) values[values.length - 1];
        if (values.length != 4097 || values[2048] != null || first == null ||
            first != last || first.value != mark) throw new AssertionError("reference array corruption");
        return first.value + last.value;
    }

    private static void audit(int workload) {
        if (workload == 0) return;
        if (workload == 6) {
            for (int i = 0; i < FRAG_LONG_SLOTS; i++) {
                byte[] p = fragLong[i];
                if (p == null || p[0] != (byte) fragLongMarks[i] || p[p.length - 1] != (byte) fragLongMarks[i]) {
                    throw new AssertionError("retained fragmentation long array corruption");
                }
            }
            for (int i = 0; i < FRAG_SMALL_SLOTS; i++) {
                byte[] p = fragSmall[i];
                if (p == null || p[0] != (byte) fragSmallMarks[i] || p[p.length - 1] != (byte) fragSmallMarks[i]) {
                    throw new AssertionError("retained fragmentation small array corruption");
                }
            }
            for (int i = 0; i < FRAG_DENSE_SLOTS; i++) {
                if (roots[i] != null) checkDenseReferenceArray((Object[]) roots[i], marks[i]);
            }
            return;
        }
        for (int i = 0; i < SLOTS; i++) if (roots[i] != null) {
            if (workload == 2) {
                int count = 0, sum = 0;
                for (Node p = (Node) roots[i]; p != null; p = p.next) { count++; sum += p.value; }
                if (count != 16 || sum != 16 * marks[i] + 120) throw new AssertionError("retained node corruption");
            } else if (workload == 4) {
                checkReferenceArray((Object[]) roots[i], marks[i]);
            } else {
                byte[] p = (byte[]) roots[i];
                if (p[0] != marks[i] || p[p.length - 1] != marks[i]) throw new AssertionError("retained array corruption");
            }
        }
        if (workload == 5 && mtShared != null) {
            for (int i = 0; i < MT_SHARED_SLOTS; i++) {
                Node head = mtShared[i].head;
                if (head != null) verifySmallChain(head);
            }
        }
    }

    private static long arrivals(long elapsed, long rate) {
        return elapsed / 1000000000L * rate + elapsed % 1000000000L * rate / 1000000000L;
    }

    public static void main(String[] args) throws Exception {
        String name = args[0];
        int workload = name.equals("control") ? 0
            : name.equals("allocation") ? 1
            : name.equals("roots") ? 2
            : name.equals("mixed") ? 3
            : name.equals("reference-array") ? 4
            : name.equals("multi-thread") ? 5
            : name.equals("fragmentation") ? 6
            : -1;
        long duration = Long.parseLong(args[1]) * 1000000L;
        long warmup = Long.parseLong(args[2]) * 1000000L;
        long rate = Long.parseLong(args[3]); // Zero is a closed-loop capacity screen.
        int seed = Integer.parseInt(args[4]);
        if (workload < 0 || duration <= 0 || duration > 86400000000000L
            || warmup < 0 || rate < 0 || rate > 1000000000L) throw new IllegalArgumentException();
        if (workload == 6) initFragmentation(seed);
        Thread[] helpers = workload == 5 ? startMtHelpers(seed) : null;
        Histogram service = new Histogram(), response = new Histogram();
        long[] times = new long[128], completions = new long[128], backlogs = new long[128];
        int samples = 0;
        long count = 0, checksum = 0, peakBacklog = 0, elapsed = 0;
        long offered = arrivals(duration, rate);
        try {
            long start = System.nanoTime(), n = 0;
            while (System.nanoTime() - start < warmup) sink = operation(workload, n++, seed);
            audit(workload);
            // Preserve the warmed live set. Fresh allocations and overwrites stay measured.
            start = GcTelemetry.beginMeasurement();
            long now = start;
            while (now - start < duration && (rate == 0 || count < offered)) {
                long offset = rate == 0 ? now - start : (count / rate) * 1000000000L + (count % rate) * 1000000000L / rate;
                long due = start + offset;
                while ((now = System.nanoTime()) < due) {
                    long remaining = due - now;
                    if (remaining >= 1000000L) Thread.sleep(remaining / 1000000L);
                    else Thread.yield();
                }
                if (now - start >= duration) break;
                long before = now;
                if (rate == 0) due = before;
                checksum += operation(workload, count, seed);
                now = System.nanoTime();
                service.record(now - before);
                response.record(now - due);
                count++;
                long arrived = rate == 0 ? count : Math.min(offered, arrivals(now - start, rate) + 1);
                long backlog = Math.max(0, arrived - count);
                if (backlog > peakBacklog) peakBacklog = backlog;
                if (samples < 128 && now - start >= duration / 128 * samples) {
                    times[samples] = now - start; completions[samples] = count; backlogs[samples] = backlog;
                    samples++;
                }
            }
            elapsed = GcTelemetry.endMeasurement() - start;
        } finally {
            stopMtHelpers(helpers);
        }
        sink = checksum;
        audit(workload);
        System.out.print("GC_RESULT {\"schema\":1,\"workload\":\"" + name + "\",\"duration_ns\":" + duration
            + ",\"elapsed_ns\":" + elapsed + ",\"warmup_ns\":" + warmup + ",\"rate\":" + rate
            + ",\"seed\":" + seed + ",\"completed\":" + count + ",\"offered\":" + offered
            + ",\"unfinished\":" + (rate == 0 ? 0 : Math.max(0, offered - count))
            + ",\"peak_backlog\":" + peakBacklog + ",\"checksum\":" + checksum + ",\"service\":");
        service.print(); System.out.print(",\"response\":"); response.print();
        System.out.print(",\"timeline\":[");
        for (int i = 0; i < samples; i++) {
            if (i != 0) System.out.print(",");
            System.out.print("[" + times[i] + "," + completions[i] + "," + backlogs[i] + "]");
        }
        System.out.println("]}");
    }
}
