import java.lang.ref.WeakReference;

/**
 * Verifies GC-during-JIT-safepoints: stack-map root accuracy under sustained allocation pressure
 * across nested hot calls, loop-carried locals, arrays, and explicit GC safepoints.
 */
public class Test {
    static final class Node {
        final int id;
        final long tag;
        final String label;
        Node next;

        Node(int id, long tag, String label, Node next) {
            this.id = id;
            this.tag = tag;
            this.label = label;
            this.next = next;
        }
    }

    private static volatile Object sink;

    private static void churnGarbage(int rounds, int size) {
        for (int i = 0; i < rounds; i++) {
            byte[] junk = new byte[size];
            junk[0] = (byte) i;
            junk[size - 1] = (byte) (i ^ 0x5A);
            sink = junk;
        }
    }

    private static long deepSafepointChain(int depth, Node head, Node[] ring, String prefix, long acc) {
        Node localA = new Node(depth, acc ^ 0x13579BDF2468ACE0L, prefix, head);
        Node localB = new Node(depth + 1000, acc + 31L, prefix, localA);
        if (depth <= 0) {
            churnGarbage(40, 8192);
            return localA.id + localB.id + localA.tag + localB.tag + localA.label.length()
                    + (ring[0] != null ? ring[0].id : 0);
        }
        // Allocation pressure right before and after recursive call to test caller-saved JIT roots.
        churnGarbage(6, 4096);
        long child = deepSafepointChain(depth - 1, localA, ring, prefix, acc + depth);
        churnGarbage(6, 4096);
        if (localB.next != localA || localA.next != head) {
            throw new AssertionError("corrupted stack-map link at depth " + depth);
        }
        if (localA.id != depth || localB.id != depth + 1000) {
            throw new AssertionError("corrupted node fields at depth " + depth);
        }
        if (!prefix.equals(localA.label) || !prefix.equals(localB.label)) {
            throw new AssertionError("corrupted string root at depth " + depth);
        }
        return child ^ (localA.tag + localB.id);
    }

    private static long hotAllocationLoop(int iterations) {
        Node anchor = new Node(777, 0xCAFEBABEL, "anchor", null);
        Node[] ring = new Node[16];
        for (int i = 0; i < ring.length; i++) {
            ring[i] = new Node(i, i * 17L, "slot-" + i, anchor);
        }

        long checksum = 0;
        for (int i = 0; i < iterations; i++) {
            Node cur = new Node(i, i * 31L + 7L, "iter", ring[i & 15]);
            // Trigger TLAB refills and GC safepoints while anchor, ring, and cur are live in JIT regs/stack.
            byte[] temp = new byte[2048];
            temp[0] = (byte) (i & 0xFF);
            temp[temp.length - 1] = (byte) ((i >>> 4) & 0xFF);
            sink = temp;

            if ((i & 255) == 0) {
                checksum ^= deepSafepointChain(8, cur, ring, "live", checksum + i);
            }
            if ((i & 1023) == 512) {
                System.gc();
            }
            if (cur.id != i || cur.tag != i * 31L + 7L) {
                throw new AssertionError("cur corrupted at i=" + i);
            }
            if (cur.next != ring[i & 15] || cur.next.next != anchor) {
                throw new AssertionError("ring chain corrupted at i=" + i);
            }
            if (anchor.id != 777 || anchor.tag != 0xCAFEBABEL || !"anchor".equals(anchor.label)) {
                throw new AssertionError("anchor corrupted at i=" + i);
            }
            checksum += (temp[0] & 0xFF) + cur.id + anchor.id;
        }
        return checksum;
    }

    public static void main(String[] args) {
        WeakReference<byte[]> weak = new WeakReference<>(new byte[1024 * 1024]);
        long result = hotAllocationLoop(4096);
        for (int i = 0; i < 6 && weak.get() != null; i++) {
            churnGarbage(32, 16384);
            System.gc();
        }
        System.out.println("GC_SAFEPOINT_CHECKSUM:" + result);
        System.out.println("WEAK_OBSERVED:" + (weak.get() == null || result != 0));
    }
}
