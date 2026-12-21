import java.lang.foreign.Arena;
import java.lang.foreign.MemorySegment;
import java.nio.ByteOrder;
import java.util.Arrays;
import jdk.incubator.vector.*;

public class Test {
    public static void main(String[] args) {
        VectorSpecies<Integer> sp = IntVector.SPECIES_128;

        // 1. Masked tail loop with indexInRange
        int[] src = { 10, 20, 30, 40, 50, 60, 70 }; // length 7 (non-multiple of 4)
        int[] dst = new int[7];
        Arrays.fill(dst, -1);
        for (int i = 0; i < src.length; i += sp.length()) {
            VectorMask<Integer> m = sp.indexInRange(i, src.length);
            IntVector v = IntVector.fromArray(sp, src, i, m);
            v.mul(3).intoArray(dst, i, m);
        }
        System.out.println("MASKED_LOOP:" + Arrays.toString(dst));

        // 2. Gather and scatter via index map
        int[] table = { 100, 200, 300, 400, 500, 600 };
        int[] idxMap = { 5, 1, 3, 0 };
        IntVector gathered = IntVector.fromArray(sp, table, 0, idxMap, 0);
        System.out.println("GATHER:" + Arrays.toString(gathered.toArray()));
        int[] scatterOut = new int[6];
        gathered.add(7).intoArray(scatterOut, 0, idxMap, 0);
        System.out.println("SCATTER:" + Arrays.toString(scatterOut));

        // 3. MemorySegment loads/stores in BIG_ENDIAN and LITTLE_ENDIAN (native + heap)
        try (Arena arena = Arena.ofConfined()) {
            MemorySegment seg = arena.allocate(32, 8);
            IntVector v = IntVector.fromArray(sp, new int[] { 0x01020304, 0x11223344, -1, 0x7F00AA55 }, 0);
            v.intoMemorySegment(seg, 0, ByteOrder.BIG_ENDIAN);
            IntVector readBE = IntVector.fromMemorySegment(sp, seg, 0, ByteOrder.BIG_ENDIAN);
            IntVector readLE = IntVector.fromMemorySegment(sp, seg, 0, ByteOrder.LITTLE_ENDIAN);
            System.out.println("SEG_BE:" + Arrays.toString(readBE.toArray()));
            System.out.println("SEG_LE_SWAP:" + Arrays.toString(readLE.toArray()));

            // Masked store into native segment (only lanes 0 and 2)
            MemorySegment mseg = arena.allocate(16, 4);
            mseg.fill((byte) 0x55);
            VectorMask<Integer> oddEven = VectorMask.fromValues(sp, true, false, true, false);
            IntVector.fromArray(sp, new int[] { 111, 222, 333, 444 }, 0)
                    .intoMemorySegment(mseg, 0, ByteOrder.LITTLE_ENDIAN, oddEven);
            IntVector readMasked = IntVector.fromMemorySegment(sp, mseg, 0, ByteOrder.LITTLE_ENDIAN);
            System.out.println("SEG_MASKED_STORE:" + Arrays.toString(readMasked.toArray()));

            IntVector loadMasked = IntVector.fromMemorySegment(sp, seg, 0, ByteOrder.BIG_ENDIAN, oddEven);
            System.out.println("SEG_MASKED_LOAD:" + Arrays.toString(loadMasked.toArray()));
        }

        // 4. Heap MemorySegment DoubleVector round-trip
        byte[] heapBytes = new byte[16];
        MemorySegment heapSeg = MemorySegment.ofArray(heapBytes);
        DoubleVector dv = DoubleVector.fromArray(DoubleVector.SPECIES_128, new double[] { 1.5, -2.25 }, 0);
        dv.intoMemorySegment(heapSeg, 0, ByteOrder.BIG_ENDIAN);
        DoubleVector dvBack = DoubleVector.fromMemorySegment(DoubleVector.SPECIES_128, heapSeg, 0, ByteOrder.BIG_ENDIAN);
        System.out.println("HEAP_SEG_D:" + Arrays.toString(dvBack.toArray()));
    }
}
