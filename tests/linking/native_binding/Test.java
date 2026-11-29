import java.util.Arrays;

public class Test {
    public static void main(String[] args) {
        nativeArgumentsAndReturns();
        System.out.println("Native binding passed");
    }

    static void nativeArgumentsAndReturns() {
        int floatBits = 0x7fc01234;
        float f = Float.intBitsToFloat(floatBits);
        if (Float.floatToRawIntBits(f) != floatBits) {
            throw new AssertionError("Float native roundtrip failed");
        }
        long doubleBits = 0x7ff8_0000_0000_5678L;
        double d = Double.longBitsToDouble(doubleBits);
        if (Double.doubleToRawLongBits(d) != doubleBits) {
            throw new AssertionError("Double native roundtrip failed");
        }
        int[] src = {10, 20, 30, 40, 50};
        int[] dst = new int[5];
        System.arraycopy(src, 1, dst, 2, 3);
        if (!Arrays.equals(dst, new int[]{0, 0, 20, 30, 40})) {
            throw new AssertionError("System.arraycopy native call failed: " + Arrays.toString(dst));
        }
        Object marker = new Object();
        if (marker.getClass() != Object.class || System.identityHashCode(null) != 0) {
            throw new AssertionError("Object/System native descriptor mismatch");
        }
        if (StrictMath.sin(0.0) != 0.0 || StrictMath.pow(2.0, 10.0) != 1024.0) {
            throw new AssertionError("StrictMath native double arguments/return failed");
        }
    }
}
