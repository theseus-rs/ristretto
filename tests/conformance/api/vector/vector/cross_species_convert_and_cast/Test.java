import java.util.Arrays;
import jdk.incubator.vector.*;

public class Test {
    public static void main(String[] args) {
        // 1. Widening & narrowing convertShape across SPECIES_128 / SPECIES_256
        IntVector iv = IntVector.fromArray(IntVector.SPECIES_128, new int[] { -10, 0, 42, 100000 }, 0);
        LongVector lv0 = (LongVector) iv.convertShape(VectorOperators.I2L, LongVector.SPECIES_128, 0);
        LongVector lv1 = (LongVector) iv.convertShape(VectorOperators.I2L, LongVector.SPECIES_128, 1);
        System.out.println("I2L_0:" + Arrays.toString(lv0.toArray()));
        System.out.println("I2L_1:" + Arrays.toString(lv1.toArray()));

        LongVector lv256 = (LongVector) iv.convertShape(VectorOperators.I2L, LongVector.SPECIES_256, 0);
        System.out.println("I2L_256:" + Arrays.toString(lv256.toArray()));

        // Same-shape convert: I2F, F2I, L2D, D2L
        FloatVector fv = (FloatVector) iv.convert(VectorOperators.I2F, 0);
        System.out.println("I2F:" + Arrays.toString(fv.toArray()));
        IntVector backI = (IntVector) fv.convert(VectorOperators.F2I, 0);
        System.out.println("F2I:" + Arrays.toString(backI.toArray()));

        DoubleVector dv = (DoubleVector) lv0.convert(VectorOperators.L2D, 0);
        System.out.println("L2D:" + Arrays.toString(dv.toArray()));

        // Sign-extending B2I on all JDKs, plus zero-extending ZERO_EXTEND_B2I on JDK 21+
        // (OpenJDK 17 incubator ZERO_EXTEND_B2I throws IAE due to JDK-8284960).
        ByteVector bv = ByteVector.fromArray(ByteVector.SPECIES_64, new byte[] { -1, -128, 0, 1, 42, 127, -2, 16 }, 0);
        IntVector sB2I = (IntVector) bv.convertShape(VectorOperators.B2I, IntVector.SPECIES_256, 0);
        System.out.println("SB2I:" + Arrays.toString(sB2I.toArray()));
        if (Runtime.version().feature() >= 21) {
            IntVector uB2I = (IntVector) bv.convertShape(VectorOperators.ZERO_EXTEND_B2I, IntVector.SPECIES_256, 0);
            System.out.println("UB2I:" + Arrays.toString(uB2I.toArray()));
        }

        // castShape contracting Int256 -> Short128
        IntVector i256 = IntVector.fromArray(IntVector.SPECIES_256,
                new int[] { 1, -2, 300, -400, 32767, -32768, 65537, 0 }, 0);
        ShortVector s128 = (ShortVector) i256.castShape(ShortVector.SPECIES_128, 0);
        System.out.println("CAST_I256_S128:" + Arrays.toString(s128.toArray()));

        // reinterpretShape: Float128 <-> Int128 bitwise preservation
        FloatVector fBits = FloatVector.fromArray(FloatVector.SPECIES_128, new float[] { 1.0f, -2.5f, 0.0f, -0.0f }, 0);
        IntVector asInts = (IntVector) fBits.reinterpretShape(IntVector.SPECIES_128, 0);
        System.out.println("REINTERP_F2I:" + Arrays.toString(asInts.toArray()));
        FloatVector roundtrip = (FloatVector) asInts.reinterpretShape(FloatVector.SPECIES_128, 0);
        int[] bitsCheck = new int[4];
        for (int i = 0; i < 4; i++) {
            bitsCheck[i] = Float.floatToIntBits(roundtrip.lane(i));
        }
        System.out.println("REINTERP_BACK:" + Arrays.toString(bitsCheck));
    }
}
