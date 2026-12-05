import java.util.Arrays;
import jdk.incubator.vector.ByteVector;
import jdk.incubator.vector.DoubleVector;
import jdk.incubator.vector.FloatVector;
import jdk.incubator.vector.IntVector;
import jdk.incubator.vector.LongVector;
import jdk.incubator.vector.VectorMask;
import jdk.incubator.vector.VectorOperators;
import jdk.incubator.vector.VectorShuffle;

public class Test {
    public static void main(String[] args) {
        int[] a = { 10, -20, 30, -40 };
        int[] b = { 10, 5, 25, -40 };
        IntVector va = IntVector.fromArray(IntVector.SPECIES_128, a, 0);
        IntVector vb = IntVector.fromArray(IntVector.SPECIES_128, b, 0);

        // Reductions
        System.out.println("int_add=" + va.reduceLanes(VectorOperators.ADD));
        System.out.println("int_mul=" + va.reduceLanes(VectorOperators.MUL));
        System.out.println("int_min=" + va.reduceLanes(VectorOperators.MIN));
        System.out.println("int_max=" + va.reduceLanes(VectorOperators.MAX));
        System.out.println("int_and=" + va.reduceLanes(VectorOperators.AND));
        System.out.println("int_or=" + va.reduceLanes(VectorOperators.OR));
        System.out.println("int_xor=" + va.reduceLanes(VectorOperators.XOR));

        // Float reductions including -0.0
        FloatVector negZeros = FloatVector.fromArray(
                FloatVector.SPECIES_128, new float[] { -0.0f, -0.0f, -0.0f, -0.0f }, 0);
        System.out.println("flt_neg0_add_bits=" + Float.floatToRawIntBits(negZeros.reduceLanes(VectorOperators.ADD)));
        FloatVector fv = FloatVector.fromArray(
                FloatVector.SPECIES_128, new float[] { 1.5f, -2.0f, 3.0f, 4.0f }, 0);
        System.out.println("flt_red=" + fv.reduceLanes(VectorOperators.ADD) + ","
                + fv.reduceLanes(VectorOperators.MUL) + ","
                + fv.reduceLanes(VectorOperators.MIN) + ","
                + fv.reduceLanes(VectorOperators.MAX));

        // Comparisons & Masks
        VectorMask<Integer> eq = va.compare(VectorOperators.EQ, vb);
        VectorMask<Integer> lt = va.compare(VectorOperators.LT, vb);
        VectorMask<Integer> ge = va.compare(VectorOperators.GE, vb);
        System.out.println("eq=" + eq.toLong() + "," + eq.trueCount() + "," + eq.firstTrue()
                + "," + eq.lastTrue() + "," + eq.anyTrue() + "," + eq.allTrue());
        System.out.println("lt=" + lt.toLong() + ",ge=" + ge.toLong());
        VectorMask<Integer> allT = eq.or(eq.not());
        VectorMask<Integer> allF = eq.and(eq.not());
        System.out.println("allT=" + allT.allTrue() + "," + allT.anyTrue()
                + ",allF=" + allF.allTrue() + "," + allF.anyTrue());

        // Blend
        int[] blended = new int[4];
        va.blend(vb, lt).intoArray(blended, 0);
        System.out.println("blend=" + Arrays.toString(blended));

        // Extract / Insert
        IntVector updated = va.withLane(2, 999);
        System.out.println("lane=" + va.lane(1) + "," + updated.lane(2) + "," + updated.lane(3));

        // Shuffle / Rearrange / Slice
        VectorShuffle<Integer> shuf = VectorShuffle.fromValues(IntVector.SPECIES_128, 3, 2, 1, 0);
        int[] rev = new int[4];
        va.rearrange(shuf).intoArray(rev, 0);
        System.out.println("rearrange=" + Arrays.toString(rev));
        int[] sliced = new int[4];
        va.slice(2, vb).intoArray(sliced, 0);
        System.out.println("slice=" + Arrays.toString(sliced));

        // Convert & reinterpretAsBytes round-trip (portable across JDK 17/21/25)
        DoubleVector dv = (DoubleVector) va.convertShape(VectorOperators.I2D, DoubleVector.SPECIES_128, 0);
        System.out.println("convert=" + dv.lane(0) + "," + dv.lane(1));
        byte[] raw = new byte[16];
        va.reinterpretAsBytes().intoArray(raw, 0);
        IntVector roundTrip = ByteVector.fromArray(ByteVector.SPECIES_128, raw, 0).reinterpretAsInts();
        int[] rt = new int[4];
        roundTrip.intoArray(rt, 0);
        System.out.println("byte_rt=" + Arrays.toString(rt));

        // Long compare
        LongVector la = LongVector.fromArray(LongVector.SPECIES_128, new long[] { -1L, 5L }, 0);
        LongVector lb = LongVector.fromArray(LongVector.SPECIES_128, new long[] { 1L, 5L }, 0);
        System.out.println("long_lt=" + la.compare(VectorOperators.LT, lb).toLong()
                + ",eq=" + la.compare(VectorOperators.EQ, lb).toLong());

        // Bounds check
        try {
            IntVector.fromArray(IntVector.SPECIES_128, a, 2);
            System.out.println("oob=missing");
        } catch (IndexOutOfBoundsException e) {
            System.out.println("oob=caught");
        }
    }
}
