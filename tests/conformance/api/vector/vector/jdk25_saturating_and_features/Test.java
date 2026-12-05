import java.util.Arrays;
import jdk.incubator.vector.ByteVector;
import jdk.incubator.vector.DoubleVector;
import jdk.incubator.vector.FloatVector;
import jdk.incubator.vector.IntVector;
import jdk.incubator.vector.LongVector;
import jdk.incubator.vector.ShortVector;
import jdk.incubator.vector.VectorOperators;

public class Test {
    public static void main(String[] args) {
        // Byte saturating & unsigned ops (JDK 25)
        byte[] ba = { 120, -120, 0, -1, 50, -50, 127, -128, 10, 20, -10, -20, 100, -100, 1, -1 };
        byte[] bb = { 20, -20, 1, 2, 100, -100, 1, -1, 10, 30, -10, -30, 50, -50, 127, -128 };
        ByteVector bv1 = ByteVector.fromArray(ByteVector.SPECIES_128, ba, 0);
        ByteVector bv2 = ByteVector.fromArray(ByteVector.SPECIES_128, bb, 0);
        byte[] bout = new byte[16];
        bv1.lanewise(VectorOperators.SADD, bv2).intoArray(bout, 0);
        System.out.println("b_sadd=" + Arrays.toString(bout));
        bv1.lanewise(VectorOperators.SSUB, bv2).intoArray(bout, 0);
        System.out.println("b_ssub=" + Arrays.toString(bout));
        bv1.lanewise(VectorOperators.SUADD, bv2).intoArray(bout, 0);
        System.out.println("b_suadd=" + Arrays.toString(bout));
        bv1.lanewise(VectorOperators.SUSUB, bv2).intoArray(bout, 0);
        System.out.println("b_susub=" + Arrays.toString(bout));
        bv1.lanewise(VectorOperators.UMIN, bv2).intoArray(bout, 0);
        System.out.println("b_umin=" + Arrays.toString(bout));
        bv1.lanewise(VectorOperators.UMAX, bv2).intoArray(bout, 0);
        System.out.println("b_umax=" + Arrays.toString(bout));

        // Short saturating ops
        short[] sa = { 32700, -32700, 0, -1, 100, -100, 32767, -32768 };
        short[] sb = { 200, -200, 1, 2, 200, -200, 1, -1 };
        ShortVector sv1 = ShortVector.fromArray(ShortVector.SPECIES_128, sa, 0);
        ShortVector sv2 = ShortVector.fromArray(ShortVector.SPECIES_128, sb, 0);
        short[] sout = new short[8];
        sv1.lanewise(VectorOperators.SADD, sv2).intoArray(sout, 0);
        System.out.println("s_sadd=" + Arrays.toString(sout));
        sv1.lanewise(VectorOperators.SSUB, sv2).intoArray(sout, 0);
        System.out.println("s_ssub=" + Arrays.toString(sout));

        // Int unsigned min/max
        IntVector iv1 = IntVector.fromArray(IntVector.SPECIES_128, new int[] { -1, 0, Integer.MIN_VALUE, 42 }, 0);
        IntVector iv2 = IntVector.fromArray(IntVector.SPECIES_128, new int[] { 1, -1, Integer.MAX_VALUE, -42 }, 0);
        int[] iout = new int[4];
        iv1.lanewise(VectorOperators.UMIN, iv2).intoArray(iout, 0);
        System.out.println("i_umin=" + Arrays.toString(iout));
        iv1.lanewise(VectorOperators.UMAX, iv2).intoArray(iout, 0);
        System.out.println("i_umax=" + Arrays.toString(iout));

        // Unsigned comparisons (JDK 19+)
        LongVector la = LongVector.fromArray(LongVector.SPECIES_128, new long[] { -1L, 5L }, 0);
        LongVector lb = LongVector.fromArray(LongVector.SPECIES_128, new long[] { 1L, 5L }, 0);
        System.out.println("long_ult=" + la.compare(VectorOperators.ULT, lb).toLong()
                + ",ugt=" + la.compare(VectorOperators.UGT, lb).toLong());

        // Transcendental math (VectorMathLibrary)
        FloatVector fv = FloatVector.fromArray(FloatVector.SPECIES_128, new float[] { 0.0f, 1.0f, 0.5f, -0.5f }, 0);
        float[] fout = new float[4];
        fv.lanewise(VectorOperators.SIN).intoArray(fout, 0);
        System.out.println("sin_ok=" + (Math.abs(fout[0]) < 1e-6f && Math.abs(fout[1] - (float) Math.sin(1.0)) < 1e-5f));
        DoubleVector dv = DoubleVector.fromArray(DoubleVector.SPECIES_128, new double[] { 0.0, 1.0 }, 0);
        double[] dout = new double[2];
        dv.lanewise(VectorOperators.EXP).intoArray(dout, 0);
        System.out.println("exp_ok=" + (Math.abs(dout[0] - 1.0) < 1e-12 && Math.abs(dout[1] - Math.E) < 1e-12));
    }
}
