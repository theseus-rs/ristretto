import java.util.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        BitSet b1 = new BitSet();
        b1.set(0);
        b1.set(5, 10);
        b1.set(70);
        Checks.assertEquals(b1.cardinality(), 7, "cardinality");
        Checks.assertEquals(b1.nextSetBit(1), 5, "nextSetBit");
        Checks.assertEquals(b1.nextClearBit(5), 10, "nextClearBit");
        Checks.assertEquals(b1.length(), 71, "length");

        byte[] raw = b1.toByteArray();
        BitSet restored = BitSet.valueOf(raw);
        Checks.assertEquals(restored, b1, "BitSet byte[] round-trip");

        BitSet b2 = new BitSet();
        b2.set(5, 8);
        b1.andNot(b2);
        Checks.assertEquals(b1.cardinality(), 4, "andNot cardinality");
        b1.flip(0, 2);
        Checks.assertFalse(b1.get(0), "flipped 0");
        Checks.assertTrue(b1.get(1), "flipped 1");

        // Spliterator splitting & characteristics
        List<Integer> list = Arrays.asList(1, 2, 3, 4, 5, 6, 7, 8);
        Spliterator<Integer> sp1 = list.spliterator();
        Checks.assertTrue(sp1.hasCharacteristics(Spliterator.SIZED | Spliterator.ORDERED), "characteristics");
        Spliterator<Integer> sp2 = sp1.trySplit();
        Checks.assertTrue(sp2 != null, "trySplit non-null");
        final int[] sum = new int[]{0};
        sp1.forEachRemaining(v -> sum[0] += v);
        sp2.forEachRemaining(v -> sum[0] += v);
        Checks.assertEquals(sum[0], 36, "split sum");

        System.out.println("API.UTIL.BITSET_AND_SPLITERATOR passed");
    }
}
