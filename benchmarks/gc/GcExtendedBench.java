import java.lang.ref.PhantomReference;
import java.lang.ref.Reference;
import java.lang.ref.ReferenceQueue;
import java.lang.ref.SoftReference;
import java.lang.ref.WeakReference;
import java.lang.reflect.Method;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicLong;
import java.util.concurrent.atomic.AtomicReference;

/**
 * Extended GC performance regimes complementing {@link GcBench} (Java 8-25 compatible):
 * <ul>
 *   <li>{@code high-occupancy}: sustained allocation churn at 50%-75% retained live set</li>
 *   <li>{@code scaling-matrix}: configurable N concurrent mutators mutating local &amp; shared graphs</li>
 *   <li>{@code dense-old-to-young}: old-gen HashMap/array containers densely writing young refs</li>
 *   <li>{@code references}: high-volume Weak/Soft/Phantom (+ Cleaner on Java 9+) processing</li>
 *   <li>{@code rss-uncommit}: heap burst -&gt; drop live set to ~5% -&gt; GC + RSS uncommit sampling</li>
 * </ul>
 */
public final class GcExtendedBench {
    private static volatile long sink;

    private static final class Payload {
        final int tag;
        final byte[] data;
        volatile Payload next;

        Payload(int tag, int size, Payload next) {
            this.tag = tag;
            this.data = new byte[size];
            if (size > 0) {
                this.data[0] = (byte) tag;
                this.data[size - 1] = (byte) (tag ^ 0x5A);
            }
            this.next = next;
        }

        void verify() {
            if (data.length > 0 && (data[0] != (byte) tag || data[data.length - 1] != (byte) (tag ^ 0x5A))) {
                throw new AssertionError("payload corruption for tag=" + tag);
            }
        }
    }

    private static final class Histogram {
        final long[] counts = new long[4096];
        long maxNs;

        void record(long ns) {
            if (ns < 0) return;
            if (ns > maxNs) maxNs = ns;
            long us = (ns + 999L) / 1000L;
            int idx;
            if (us <= 1024L) {
                idx = (int) us;
            } else {
                int exp = 63 - Long.numberOfLeadingZeros(us);
                long width = 1L << (exp - 6);
                long delta = us - (1L << exp);
                idx = Math.min(counts.length - 1, 1024 + (exp - 10) * 64 + (int) ((delta + width - 1) / width));
            }
            counts[idx]++;
        }

        long percentileUs(double q) {
            long total = 0;
            for (long c : counts) total += c;
            if (total == 0) return 0;
            long target = Math.max(1L, (long) Math.ceil(total * q));
            long acc = 0;
            for (int i = 0; i < counts.length; i++) {
                acc += counts[i];
                if (acc >= target) {
                    if (i <= 1024) return i;
                    int rel = i - 1024;
                    int exp = 10 + rel / 64;
                    return (1L << exp) + (rel % 64) * (1L << (exp - 6));
                }
            }
            return (maxNs + 999L) / 1000L;
        }
    }

    private static final class OptionalCleaner {
        final Object instance;
        final Method registerMethod;

        private OptionalCleaner(Object instance, Method registerMethod) {
            this.instance = instance;
            this.registerMethod = registerMethod;
        }

        static OptionalCleaner tryCreate() {
            try {
                Class<?> cleanerClass = Class.forName("java.lang.ref.Cleaner");
                Method create = cleanerClass.getMethod("create");
                Method register = cleanerClass.getMethod("register", Object.class, Runnable.class);
                return new OptionalCleaner(create.invoke(null), register);
            } catch (Throwable ignored) {
                // Java 8 does not include java.lang.ref.Cleaner.
                return null;
            }
        }

        void register(Object obj, Runnable action) {
            try {
                registerMethod.invoke(instance, obj, action);
            } catch (ReflectiveOperationException e) {
                throw new RuntimeException(e);
            }
        }
    }

    private static void runHighOccupancy(int heapMib, int occupancyPct, int seconds) {
        long targetBytes = (long) heapMib * 1024L * 1024L * occupancyPct / 100L;
        int chunkSize = 4096;
        int slots = (int) Math.max(128L, targetBytes / (chunkSize + 64L));
        byte[][] retained = new byte[slots][];
        for (int i = 0; i < slots; i++) {
            byte[] b = new byte[chunkSize];
            b[0] = (byte) i;
            b[chunkSize - 1] = (byte) (i ^ 0x3C);
            retained[i] = b;
        }

        Histogram hist = new Histogram();
        long ops = 0;
        long checksum = 0;
        long start = System.nanoTime();
        long durationNs = seconds * 1_000_000_000L;
        while (System.nanoTime() - start < durationNs) {
            long t0 = System.nanoTime();
            int idx = (int) ((ops * 31L) % slots);
            byte[] fresh = new byte[chunkSize];
            fresh[0] = (byte) idx;
            fresh[chunkSize - 1] = (byte) (idx ^ 0x3C);
            if ((ops & 3L) == 0L) {
                retained[idx] = fresh;
            }
            byte[] existing = retained[(idx + 7) % slots];
            if (existing[0] != (byte) ((idx + 7) % slots)) {
                throw new AssertionError("high-occupancy retention corruption");
            }
            checksum += existing[0] + fresh[chunkSize - 1];
            hist.record(System.nanoTime() - t0);
            ops++;
        }
        sink = checksum + retained.length;
        long elapsedNs = System.nanoTime() - start;
        emitResult("high-occupancy", ops, elapsedNs, hist,
            "\"heap_mib\":" + heapMib + ",\"occupancy_pct\":" + occupancyPct + ",\"live_slots\":" + slots);
    }

    private static void runScalingMatrix(int mutators, int seconds) throws Exception {
        final int sharedSlots = 512;
        final Payload[] shared = new Payload[sharedSlots];
        final AtomicBoolean running = new AtomicBoolean(true);
        final AtomicLong totalOps = new AtomicLong(0);
        final AtomicReference<Throwable> error = new AtomicReference<>();
        final CountDownLatch ready = new CountDownLatch(mutators);
        final CountDownLatch go = new CountDownLatch(1);
        final Histogram[] hists = new Histogram[mutators];
        Thread[] threads = new Thread[mutators];

        for (int t = 0; t < mutators; t++) {
            final int tid = t;
            hists[t] = new Histogram();
            threads[t] = new Thread(() -> {
                Payload[] local = new Payload[256];
                long ops = 0;
                ready.countDown();
                try {
                    go.await();
                    while (running.get()) {
                        long t0 = System.nanoTime();
                        int tag = (int) (ops + tid * 97L) & 127;
                        Payload head = null;
                        for (int k = 0; k < 4; k++) {
                            head = new Payload(tag + k, 128, head);
                        }
                        int idx = (int) ((ops * 17L + tid * 31L) & 255L);
                        local[idx] = head;
                        shared[(idx + tid) & (sharedSlots - 1)] = head;
                        Payload peer = shared[(idx + 13) & (sharedSlots - 1)];
                        if (peer != null) peer.verify();
                        local[idx].verify();
                        hists[tid].record(System.nanoTime() - t0);
                        ops++;
                    }
                    totalOps.addAndGet(ops);
                } catch (Throwable ex) {
                    error.compareAndSet(null, ex);
                }
            }, "gc-scale-mutator-" + tid);
            threads[t].start();
        }

        ready.await();
        long start = System.nanoTime();
        go.countDown();
        Thread.sleep(seconds * 1000L);
        running.set(false);
        for (Thread th : threads) th.join(10_000L);
        long elapsedNs = System.nanoTime() - start;
        if (error.get() != null) {
            throw new AssertionError("scaling-matrix mutator error", error.get());
        }
        Histogram merged = new Histogram();
        for (Histogram h : hists) {
            if (h.maxNs > merged.maxNs) merged.maxNs = h.maxNs;
            for (int i = 0; i < merged.counts.length; i++) merged.counts[i] += h.counts[i];
        }
        emitResult("scaling-matrix", totalOps.get(), elapsedNs, merged, "\"mutators\":" + mutators);
    }

    private static void runDenseOldToYoung(int seconds) {
        // Pre-tenure an array of HashMaps + dense Object[][] tables so every write is an old->young store.
        final int buckets = 512;
        final int width = 256;
        final Object[][] oldMatrix = new Object[buckets][width];
        final HashMap<Integer, Payload> oldMap = new HashMap<>(buckets * 2);
        for (int i = 0; i < buckets; i++) {
            Payload p = new Payload(i & 127, 64, null);
            oldMap.put(i, p);
            for (int j = 0; j < width; j++) {
                oldMatrix[i][j] = p;
            }
        }
        System.gc();

        Histogram hist = new Histogram();
        long ops = 0;
        long checksum = 0;
        long start = System.nanoTime();
        long durationNs = seconds * 1_000_000_000L;
        while (System.nanoTime() - start < durationNs) {
            long t0 = System.nanoTime();
            int row = (int) (ops & (buckets - 1));
            Payload young = new Payload(row & 127, 96, null);
            oldMap.put(row, young);
            Object[] line = oldMatrix[row];
            for (int j = 0; j < width; j += 8) {
                line[j] = young;
            }
            Payload check = (Payload) line[0];
            check.verify();
            checksum += check.tag;
            hist.record(System.nanoTime() - t0);
            ops++;
        }
        sink = checksum + oldMap.size();
        emitResult("dense-old-to-young", ops, System.nanoTime() - start, hist,
            "\"old_buckets\":" + buckets + ",\"writes_per_op\":" + (width / 8 + 1));
    }

    private static void runReferences(int seconds) {
        ReferenceQueue<Payload> queue = new ReferenceQueue<>();
        OptionalCleaner cleaner = OptionalCleaner.tryCreate();
        AtomicLong cleanedCount = new AtomicLong(0);
        List<Reference<Payload>> ring = new ArrayList<>(4096);
        for (int i = 0; i < 4096; i++) ring.add(null);

        Histogram hist = new Histogram();
        long ops = 0;
        long drained = 0;
        long start = System.nanoTime();
        long durationNs = seconds * 1_000_000_000L;
        while (System.nanoTime() - start < durationNs) {
            long t0 = System.nanoTime();
            int slot = (int) (ops & 4095L);
            Payload p = new Payload(slot & 127, 256, null);
            long kind = ops & 3L;
            if (kind == 0L) {
                ring.set(slot, new WeakReference<>(p, queue));
            } else if (kind == 1L) {
                ring.set(slot, new SoftReference<>(p, queue));
            } else if (kind == 2L) {
                ring.set(slot, new PhantomReference<>(p, queue));
            } else {
                if (cleaner != null) {
                    cleaner.register(p, cleanedCount::incrementAndGet);
                }
                ring.set(slot, new WeakReference<>(p, queue));
            }
            while (queue.poll() != null) {
                drained++;
            }
            hist.record(System.nanoTime() - t0);
            ops++;
        }
        System.gc();
        while (queue.poll() != null) drained++;
        sink = drained + cleanedCount.get();
        emitResult("references", ops, System.nanoTime() - start, hist,
            "\"drained_refs\":" + drained + ",\"cleaner_runs\":" + cleanedCount.get());
    }

    private static void runRssUncommit(int burstMib, int holdSeconds) throws Exception {
        Runtime rt = Runtime.getRuntime();
        int chunkSize = 65536;
        int slots = Math.max(16, (burstMib * 1024 * 1024) / (chunkSize + 32));
        byte[][] burst = new byte[slots][];
        for (int i = 0; i < slots; i++) {
            byte[] b = new byte[chunkSize];
            b[0] = (byte) i;
            b[chunkSize - 1] = (byte) (i ^ 0x7F);
            burst[i] = b;
        }
        long peakUsed = rt.totalMemory() - rt.freeMemory();
        long peakTotal = rt.totalMemory();

        // Retain only 5% of burst live set and release 95%.
        int keep = Math.max(1, slots / 20);
        for (int i = keep; i < slots; i++) {
            burst[i] = null;
        }
        for (int c = 0; c < 4; c++) {
            System.gc();
            Thread.sleep(Math.max(100L, (holdSeconds * 1000L) / 4L));
        }
        long postUsed = rt.totalMemory() - rt.freeMemory();
        long postTotal = rt.totalMemory();
        sink = burst[0][0];
        System.out.println("GC_EXT_RESULT {\"schema\":1,\"workload\":\"rss-uncommit\""
            + ",\"burst_mib\":" + burstMib
            + ",\"peak_used_bytes\":" + peakUsed
            + ",\"peak_total_bytes\":" + peakTotal
            + ",\"post_used_bytes\":" + postUsed
            + ",\"post_total_bytes\":" + postTotal
            + ",\"reclaimed_ratio\":" + (peakUsed > 0 ? (double) (peakUsed - postUsed) / peakUsed : 0.0)
            + "}");
    }

    private static void emitResult(String workload, long ops, long elapsedNs, Histogram hist, String extraJson) {
        double secs = Math.max(1e-9, elapsedNs / 1_000_000_000.0);
        double opsPerSec = ops / secs;
        System.out.println("GC_EXT_RESULT {\"schema\":1,\"workload\":\"" + workload + "\""
            + ",\"ops\":" + ops
            + ",\"elapsed_ns\":" + elapsedNs
            + ",\"ops_per_sec\":" + opsPerSec
            + ",\"p50_us\":" + hist.percentileUs(0.50)
            + ",\"p99_us\":" + hist.percentileUs(0.99)
            + ",\"p999_us\":" + hist.percentileUs(0.999)
            + ",\"max_us\":" + ((hist.maxNs + 999L) / 1000L)
            + "," + extraJson
            + "}");
    }

    public static void main(String[] args) throws Exception {
        if (args.length < 1) {
            throw new IllegalArgumentException(
                "Usage: GcExtendedBench <high-occupancy|scaling-matrix|dense-old-to-young|references|rss-uncommit> [args...]");
        }
        String workload = args[0];
        switch (workload) {
            case "high-occupancy":
                runHighOccupancy(
                    args.length > 1 ? Integer.parseInt(args[1]) : 512,
                    args.length > 2 ? Integer.parseInt(args[2]) : 60,
                    args.length > 3 ? Integer.parseInt(args[3]) : 5
                );
                break;
            case "scaling-matrix":
                runScalingMatrix(
                    args.length > 1 ? Integer.parseInt(args[1]) : 4,
                    args.length > 2 ? Integer.parseInt(args[2]) : 5
                );
                break;
            case "dense-old-to-young":
                runDenseOldToYoung(args.length > 1 ? Integer.parseInt(args[1]) : 5);
                break;
            case "references":
                runReferences(args.length > 1 ? Integer.parseInt(args[1]) : 5);
                break;
            case "rss-uncommit":
                runRssUncommit(
                    args.length > 1 ? Integer.parseInt(args[1]) : 128,
                    args.length > 2 ? Integer.parseInt(args[2]) : 2
                );
                break;
            default:
                throw new IllegalArgumentException("Unknown extended GC workload: " + workload);
        }
    }
}
