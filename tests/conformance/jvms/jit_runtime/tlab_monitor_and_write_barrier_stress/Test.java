import java.lang.ref.SoftReference;
import java.lang.ref.WeakReference;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;
import java.util.concurrent.atomic.AtomicReferenceArray;

/**
 * Conformance and regression test exercising:
 * 1. Nested JIT allocations interleaved with contended static/instance monitor bias revocation
 *    and GC safepoints/handshakes (guards TLAB cursor/epoch preservation across nested frames).
 * 2. Hot JIT AtomicReference and AtomicReferenceArray reference updates (set, lazySet, getAndSet,
 *    compareAndSet) linking young allocations into old-gen containers under concurrent GC (guards
 *    SATB pre-write and card-mark post-write barriers).
 * 3. Concurrent WeakReference/SoftReference liveness alongside mutators and GC cycles.
 */
public class Test {
    static final class Node {
        final int id;
        final long magic;
        final Node child;
        final byte[] payload;

        Node(int id, Node child, int payloadLen) {
            this.id = id;
            this.magic = 0x51A7C0DE00000000L ^ ((long) id * 0x9E3779B97F4A7C15L);
            this.child = child;
            this.payload = new byte[payloadLen];
            if (payloadLen > 0) {
                this.payload[0] = (byte) id;
                this.payload[payloadLen - 1] = (byte) (id ^ 0x5A);
            }
        }

        void verify(int expectedId) {
            long expectedMagic = 0x51A7C0DE00000000L ^ ((long) expectedId * 0x9E3779B97F4A7C15L);
            if (this.id != expectedId || this.magic != expectedMagic) {
                throw new AssertionError("corrupt node id=" + this.id + " expected=" + expectedId);
            }
            if (this.payload == null || this.payload.length == 0) {
                throw new AssertionError("missing payload for id=" + expectedId);
            }
            if (this.payload[0] != (byte) expectedId
                || this.payload[this.payload.length - 1] != (byte) (expectedId ^ 0x5A)) {
                throw new AssertionError("corrupt payload bytes for id=" + expectedId);
            }
        }
    }

    private static long staticCounter = 0L;
    private static final Object SHARED_MONITOR = new Object();
    private static long instanceCounter = 0L;
    private static volatile Object garbageSink;

    private static synchronized void staticLockedStep(int delta) {
        staticCounter += delta;
    }

    private static void instanceLockedStep(int delta) {
        synchronized (SHARED_MONITOR) {
            instanceCounter += delta;
        }
    }

    private static Node nestedAllocAndLock(int depth, int seed) {
        Node local = new Node(seed + depth, null, 32 + ((seed + depth) & 63));
        // Interleave allocation with static & instance monitor acquisition to force bias revocation
        // while this thread holds an active JIT TLAB cursor.
        staticLockedStep(1);
        if ((depth & 1) == 0) {
            instanceLockedStep(1);
        }
        Node child = null;
        if (depth > 0) {
            child = nestedAllocAndLock(depth - 1, seed + 7);
        }
        Node parent = new Node(seed + depth + 10000, child, 24 + (depth & 31));
        local.verify(seed + depth);
        parent.verify(seed + depth + 10000);
        if (child != null) {
            child.verify(seed + 7 + (depth - 1) + 10000);
        }
        return parent;
    }

    private static void mutateOldGenSlot(
        AtomicReference<Node> refHolder,
        AtomicReferenceArray<Node> arrayHolder,
        int slot,
        int iter
    ) {
        int baseId = (slot << 16) | iter;
        Node leaf = new Node(baseId + 1, null, 48 + (iter & 31));
        Node fresh = new Node(baseId, leaf, 40 + (iter & 31));

        // Exercise plain/volatile set, lazySet, getAndSet, and compareAndSet paths in hot JIT code.
        int mode = iter & 3;
        if (mode == 0) {
            refHolder.set(fresh);
            arrayHolder.set(slot, fresh);
        } else if (mode == 1) {
            refHolder.lazySet(fresh);
            arrayHolder.lazySet(slot, fresh);
        } else if (mode == 2) {
            Node prev = refHolder.getAndSet(fresh);
            if (prev != null) {
                prev.verify(prev.id);
            }
            Node arrPrev = arrayHolder.getAndSet(slot, fresh);
            if (arrPrev != null) {
                arrPrev.verify(arrPrev.id);
            }
        } else {
            Node cur = refHolder.get();
            if (!refHolder.compareAndSet(cur, fresh)) {
                refHolder.set(fresh);
            }
            Node arrCur = arrayHolder.get(slot);
            if (!arrayHolder.compareAndSet(slot, arrCur, fresh)) {
                arrayHolder.set(slot, fresh);
            }
        }
    }

    @SuppressWarnings("unchecked")
    public static void main(String[] args) throws Exception {
        final int workers = 4;
        final int nestedRounds = 240;
        final int depth = 6;
        final int slotsPerWorker = 16;
        final int barrierRounds = 320;

        // Allocate holders and force promotion into old-gen before mutating them.
        final AtomicReference<Node>[] refHolders = new AtomicReference[workers * slotsPerWorker];
        final AtomicReferenceArray<Node> arrayHolder = new AtomicReferenceArray<>(workers * slotsPerWorker);
        final Node[] pinnedReferents = new Node[workers * 4];
        final WeakReference<Node>[] pinnedWeaks = new WeakReference[pinnedReferents.length];
        final SoftReference<Node>[] pinnedSofts = new SoftReference[pinnedReferents.length];
        for (int i = 0; i < refHolders.length; i++) {
            Node initLeaf = new Node(i + 500000, null, 32);
            Node init = new Node(i + 400000, initLeaf, 32);
            refHolders[i] = new AtomicReference<>(init);
            arrayHolder.set(i, init);
        }
        for (int i = 0; i < pinnedReferents.length; i++) {
            pinnedReferents[i] = new Node(900000 + i, null, 64);
            pinnedWeaks[i] = new WeakReference<>(pinnedReferents[i]);
            pinnedSofts[i] = new SoftReference<>(pinnedReferents[i]);
        }
        System.gc();

        final AtomicBoolean stopGc = new AtomicBoolean(false);
        final AtomicInteger errors = new AtomicInteger(0);
        final CountDownLatch startGate = new CountDownLatch(1);

        Thread gcChurner = new Thread(new Runnable() {
            public void run() {
                int step = 0;
                while (!stopGc.get()) {
                    byte[] junk = new byte[4096];
                    junk[0] = (byte) step;
                    garbageSink = junk;
                    WeakReference<byte[]> ephemeral = new WeakReference<>(new byte[1024]);
                    byte[] arr = ephemeral.get();
                    if (arr != null && arr.length != 1024) {
                        errors.incrementAndGet();
                    }
                    if ((step & 63) == 0) {
                        System.gc();
                    }
                    step++;
                }
            }
        });
        gcChurner.start();

        Thread[] threads = new Thread[workers];
        for (int w = 0; w < workers; w++) {
            final int workerId = w;
            threads[w] = new Thread(new Runnable() {
                public void run() {
                    try {
                        startGate.await();
                        // Phase 1: nested JIT allocations + monitor bias revocation.
                        for (int r = 0; r < nestedRounds; r++) {
                            Node root = nestedAllocAndLock(depth, workerId * 1000 + r);
                            int expectedRootId = workerId * 1000 + r + depth + 10000;
                            root.verify(expectedRootId);
                            Node cur = root;
                            int d = depth;
                            int s = workerId * 1000 + r;
                            while (cur != null) {
                                cur.verify(s + d + 10000);
                                cur = cur.child;
                                d--;
                                s += 7;
                            }
                            if (d != -1) {
                                errors.incrementAndGet();
                            }
                        }

                        // Phase 2: old-gen AtomicReference & AtomicReferenceArray barrier stress.
                        int baseSlot = workerId * slotsPerWorker;
                        for (int iter = 0; iter < barrierRounds; iter++) {
                            int slot = baseSlot + (iter % slotsPerWorker);
                            mutateOldGenSlot(refHolders[slot], arrayHolder, slot, iter);
                        }
                    } catch (Throwable t) {
                        t.printStackTrace();
                        errors.incrementAndGet();
                    }
                }
            });
            threads[w].start();
        }

        startGate.countDown();
        for (int w = 0; w < workers; w++) {
            threads[w].join();
        }
        stopGc.set(true);
        gcChurner.join();

        // Final GC and full structural verification of every surviving old-gen slot & reference.
        System.gc();

        int verifiedRefs = 0;
        for (int slot = 0; slot < refHolders.length; slot++) {
            Node a = refHolders[slot].get();
            Node b = arrayHolder.get(slot);
            if (a == null || b == null) {
                errors.incrementAndGet();
                continue;
            }
            a.verify(a.id);
            if (a.child == null) {
                errors.incrementAndGet();
            } else {
                a.child.verify(a.id + 1);
            }
            b.verify(b.id);
            if (b.child == null) {
                errors.incrementAndGet();
            } else {
                b.child.verify(b.id + 1);
            }
            verifiedRefs++;
        }

        int verifiedPinned = 0;
        for (int i = 0; i < pinnedReferents.length; i++) {
            Node strong = pinnedReferents[i];
            Node viaWeak = pinnedWeaks[i].get();
            Node viaSoft = pinnedSofts[i].get();
            strong.verify(900000 + i);
            if (viaWeak != strong || viaSoft != strong) {
                errors.incrementAndGet();
            } else {
                verifiedPinned++;
            }
        }

        long expectedStatic = (long) workers * nestedRounds * (depth + 1);
        long expectedInstance = (long) workers * nestedRounds * ((depth / 2) + 1);
        System.out.println("ERRORS:" + errors.get());
        System.out.println("STATIC_COUNT_MATCH:" + (staticCounter == expectedStatic));
        System.out.println("INSTANCE_COUNT_MATCH:" + (instanceCounter == expectedInstance));
        System.out.println("VERIFIED_SLOTS:" + verifiedRefs + "/" + refHolders.length);
        System.out.println("VERIFIED_PINNED:" + verifiedPinned + "/" + pinnedReferents.length);
    }
}
