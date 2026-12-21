import java.util.Arrays;
import jdk.incubator.vector.*;

public class Test {
    public static void main(String[] args) {
        // 1. slice and unslice across SPECIES_128 and SPECIES_256
        IntVector a = IntVector.fromArray(IntVector.SPECIES_128, new int[] { 10, 20, 30, 40 }, 0);
        IntVector b = IntVector.fromArray(IntVector.SPECIES_128, new int[] { 50, 60, 70, 80 }, 0);
        System.out.println("SLICE1:" + Arrays.toString(a.slice(2).toArray()));
        System.out.println("SLICE2:" + Arrays.toString(a.slice(2, b).toArray()));
        System.out.println("UNSLICE1:" + Arrays.toString(a.unslice(1).toArray()));
        System.out.println("UNSLICE2:" + Arrays.toString(a.unslice(1, b, 1).toArray()));

        // 2. compress and expand
        IntVector v256 = IntVector.fromArray(IntVector.SPECIES_256,
                new int[] { 10, 20, 30, 40, 50, 60, 70, 80 }, 0);
        VectorMask<Integer> mask = VectorMask.fromValues(IntVector.SPECIES_256,
                false, true, false, true, true, false, false, true);
        IntVector compressed = v256.compress(mask);
        IntVector expanded = compressed.expand(mask);
        System.out.println("COMPRESS:" + Arrays.toString(compressed.toArray()));
        System.out.println("EXPAND:" + Arrays.toString(expanded.toArray()));
        System.out.println("MASK_STATS:" + mask.firstTrue() + "," + mask.lastTrue()
                + "," + mask.trueCount() + "," + mask.anyTrue() + "," + mask.allTrue()
                + "," + mask.toLong());

        // 3. VectorShuffle wrapIndexes, laneIsValid, masked rearrange, selectFrom
        VectorShuffle<Integer> shuf = VectorShuffle.fromValues(IntVector.SPECIES_128, 3, -1, 1, 5);
        System.out.println("SHUF_VALID:" + shuf.laneIsValid().toLong());
        VectorShuffle<Integer> wrapped = shuf.wrapIndexes();
        System.out.println("SHUF_WRAPPED:" + Arrays.toString(wrapped.toArray()));
        System.out.println("REARRANGE:" + Arrays.toString(a.rearrange(wrapped).toArray()));
        VectorMask<Integer> rmask = VectorMask.fromValues(IntVector.SPECIES_128, true, false, true, true);
        System.out.println("REARRANGE_MASKED:" + Arrays.toString(a.rearrange(wrapped, rmask).toArray()));

        IntVector idxVec = IntVector.fromArray(IntVector.SPECIES_128, new int[] { 2, 0, 3, 1 }, 0);
        System.out.println("SELECT_FROM:" + Arrays.toString(idxVec.selectFrom(a).toArray()));

        // 4. ByteVector 64-bit compress/expand/slice
        ByteVector bv = ByteVector.fromArray(ByteVector.SPECIES_64, new byte[] { 1, 2, 3, 4, 5, 6, 7, 8 }, 0);
        VectorMask<Byte> bmask = VectorMask.fromValues(ByteVector.SPECIES_64, true, false, true, false, true, true, false, false);
        System.out.println("B_COMP:" + Arrays.toString(bv.compress(bmask).toArray()));
        System.out.println("B_SLICE:" + Arrays.toString(bv.slice(3).toArray()));
    }
}
