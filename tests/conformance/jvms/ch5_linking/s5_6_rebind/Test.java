import java.util.Arrays;
public class Test {
    public static void main(String[] args) {
        int fb = 0x7fc01234;
        if (Float.floatToRawIntBits(Float.intBitsToFloat(fb)) != fb) throw new AssertionError("float");
        long db = 0x7ff8000000005678L;
        if (Double.doubleToRawLongBits(Double.longBitsToDouble(db)) != db) throw new AssertionError("double");
        int[] src = {10, 20, 30, 40, 50}, dst = new int[5];
        System.arraycopy(src, 1, dst, 2, 3);
        if (!Arrays.equals(dst, new int[]{0, 0, 20, 30, 40})) throw new AssertionError("arraycopy");
        if (StrictMath.sin(0.0) != 0.0 || StrictMath.pow(2.0, 10.0) != 1024.0) throw new AssertionError("StrictMath");
        System.out.println("JVMS.5.6.REBIND passed");
    }
}
