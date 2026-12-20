import java.util.Arrays;
import jdk.incubator.vector.*;

public class Test {
    private static String floatBits(FloatVector v) {
        int[] bits = new int[v.length()];
        for (int i = 0; i < v.length(); i++) {
            bits[i] = Float.floatToIntBits(v.lane(i));
        }
        return Arrays.toString(bits);
    }

    private static String doubleBits(DoubleVector v) {
        long[] bits = new long[v.length()];
        for (int i = 0; i < v.length(); i++) {
            bits[i] = Double.doubleToLongBits(v.lane(i));
        }
        return Arrays.toString(bits);
    }

    public static void main(String[] args) {
        // 1. FloatVector IEEE-754 special values: +0.0, -0.0, NaN, +Inf, -Inf, subnormal
        float[] fa = { 0.0f, -0.0f, Float.NaN, Float.POSITIVE_INFINITY };
        float[] fb = { -0.0f, -0.0f, 1.0f, Float.NEGATIVE_INFINITY };
        FloatVector va = FloatVector.fromArray(FloatVector.SPECIES_128, fa, 0);
        FloatVector vb = FloatVector.fromArray(FloatVector.SPECIES_128, fb, 0);

        System.out.println("F_ADD:" + floatBits(va.add(vb)));
        System.out.println("F_MIN:" + floatBits(va.min(vb)));
        System.out.println("F_MAX:" + floatBits(va.max(vb)));
        System.out.println("F_ABS:" + floatBits(va.abs()));
        System.out.println("F_NEG:" + floatBits(va.neg()));
        System.out.println("F_CMP:"
                + va.compare(VectorOperators.EQ, vb).toLong() + ","
                + va.compare(VectorOperators.NE, vb).toLong() + ","
                + va.compare(VectorOperators.LT, vb).toLong() + ","
                + va.compare(VectorOperators.GT, vb).toLong());

        // Subnormals and FMA
        double[] da = { Double.MIN_VALUE, -0.0, Double.NaN, 1.5 };
        double[] db = { 2.0, 0.0, 2.0, 2.5 };
        double[] dc = { Double.MIN_VALUE, -0.0, 3.0, -0.75 };
        DoubleVector dva = DoubleVector.fromArray(DoubleVector.SPECIES_256, da, 0);
        DoubleVector dvb = DoubleVector.fromArray(DoubleVector.SPECIES_256, db, 0);
        DoubleVector dvc = DoubleVector.fromArray(DoubleVector.SPECIES_256, dc, 0);
        System.out.println("D_FMA:" + doubleBits(dva.fma(dvb, dvc)));
        System.out.println("D_SQRT:" + doubleBits(DoubleVector.fromArray(DoubleVector.SPECIES_256,
                new double[] { 0.0, -0.0, -1.0, 16.0 }, 0).sqrt()));
        System.out.println("D_FIRST_NZ:" + doubleBits(DoubleVector.fromArray(DoubleVector.SPECIES_256,
                new double[] { 0.0, -0.0, 5.0, Double.NaN }, 0).lanewise(VectorOperators.FIRST_NONZERO, dvb)));

        // Transcendentals checked within strict deterministic tolerance
        double[] tx = { 0.0, 0.5, 1.0, 2.0 };
        DoubleVector tv = DoubleVector.fromArray(DoubleVector.SPECIES_256, tx, 0);
        double[] sinOut = tv.lanewise(VectorOperators.SIN).toArray();
        double[] cosOut = tv.lanewise(VectorOperators.COS).toArray();
        double[] expOut = tv.lanewise(VectorOperators.EXP).toArray();
        double[] logOut = DoubleVector.fromArray(DoubleVector.SPECIES_256, new double[] { 1.0, Math.E, 4.0, 10.0 }, 0)
                .lanewise(VectorOperators.LOG).toArray();
        double[] powOut = DoubleVector.fromArray(DoubleVector.SPECIES_256, new double[] { 2.0, 3.0, 4.0, 5.0 }, 0)
                .lanewise(VectorOperators.POW, DoubleVector.fromArray(DoubleVector.SPECIES_256, new double[] { 3.0, 2.0, 0.5, 0.0 }, 0))
                .toArray();
        boolean trigOk = true;
        for (int i = 0; i < 4; i++) {
            trigOk &= Math.abs(sinOut[i] - Math.sin(tx[i])) < 1e-12;
            trigOk &= Math.abs(cosOut[i] - Math.cos(tx[i])) < 1e-12;
            trigOk &= Math.abs(expOut[i] - Math.exp(tx[i])) < 1e-12;
        }
        boolean logOk = Math.abs(logOut[0]) < 1e-12
                && Math.abs(logOut[1] - 1.0) < 1e-12
                && Math.abs(logOut[2] - Math.log(4.0)) < 1e-12
                && Math.abs(logOut[3] - Math.log(10.0)) < 1e-12;
        boolean powOk = Math.abs(powOut[0] - 8.0) < 1e-12
                && Math.abs(powOut[1] - 9.0) < 1e-12
                && Math.abs(powOut[2] - 2.0) < 1e-12
                && Math.abs(powOut[3] - 1.0) < 1e-12;
        System.out.println("TRANSCENDENTALS:" + trigOk + "," + logOk + "," + powOk);
    }
}
