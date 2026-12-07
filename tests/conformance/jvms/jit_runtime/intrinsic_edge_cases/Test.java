import java.util.Arrays;

public class Test {
    private static int runIntrinsics(int seed) {
        int[] src = new int[] { 1, 2, 3, 4, 5, 6, 7, 8 };
        System.arraycopy(src, 1, src, 2, 5); // overlapping right shift
        int h = Arrays.hashCode(src);
        System.arraycopy(src, 2, src, 0, 5); // overlapping left shift
        h = h * 31 + Arrays.hashCode(src);

        String a = "alpha-beta-gamma-" + (seed & 7);
        String b = new String(a.toCharArray());
        if (!a.equals(b) || a.compareTo(b) != 0 || a.indexOf("gamma") != 11) {
            throw new AssertionError("string intrinsic mismatch");
        }
        int bits = Integer.bitCount(seed) + Integer.numberOfLeadingZeros(seed)
                + Integer.numberOfTrailingZeros(seed | 1) + Integer.reverseBytes(seed);
        long lbits = Long.bitCount(seed * 0x100000001L) + Long.reverseBytes(seed * 3L);
        return h ^ bits ^ (int) (lbits ^ (lbits >>> 32));
    }

    public static void main(String[] args) {
        int acc = 0;
        for (int i = 0; i < 4000; i++) {
            acc ^= runIntrinsics(i);
        }
        int aseCount = 0;
        Object[] objs = new String[4];
        Object[] ints = new Integer[] { Integer.valueOf(1), Integer.valueOf(2) };
        for (int i = 0; i < 1000; i++) {
            try {
                System.arraycopy(ints, 0, objs, 0, 2);
            } catch (ArrayStoreException e) {
                aseCount++;
            }
        }
        System.out.println("ACC:" + acc + " ASE:" + aseCount);
    }
}
