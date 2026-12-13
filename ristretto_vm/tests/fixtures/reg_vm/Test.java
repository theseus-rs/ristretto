public class Test {
    private static class Box {
        int i;
        long l;
        double d;
        float f;
        String s;
    }

    public static int runSwitches() {
        int sum = 0;
        for (int i = -1; i <= 6; i++) {
            switch (i) {
                case 0: sum += 11; break;
                case 1: sum += 22; break;
                case 2: sum += 33; break;
                case 3: sum += 44; break;
                case 4: sum += 55; break;
                default: sum += 7; break;
            }
            switch (i * 100) {
                case 0: sum += 3; break;
                case 200: sum += 5; break;
                case 500: sum += 9; break;
                default: sum += 1; break;
            }
        }
        return sum;
    }

    private static int fib(int n) {
        if (n <= 1) {
            return n;
        }
        return fib(n - 1) + fib(n - 2);
    }

    public static int runDeepRecursionAndOverflow() {
        int f = fib(18); // 2584
        int overflowCaught = 0;
        try {
            recurseForever(0);
        } catch (StackOverflowError e) {
            overflowCaught = 1;
        }
        return f * 10 + overflowCaught;
    }

    private static int recurseForever(int depth) {
        return recurseForever(depth + 1) + 1;
    }

    private static double combineWide(int a, long b, double c, float d, long e) {
        long bits = Double.doubleToRawLongBits(c);
        double back = Double.longBitsToDouble(bits);
        int fbits = Float.floatToRawIntBits(d);
        float fback = Float.intBitsToFloat(fbits);
        return (double) a + (double) (b + e) + back + (double) fback;
    }

    public static long runWideAndDupCompoundOps() {
        Box box = new Box();
        int[] ia = new int[] { 10, 20, 30, 40 };
        long[] la = new long[] { 100L, 200L, 300L, 400L };
        double[] da = new double[] { 1.5, 2.5, 3.5, 4.5 };

        // Triggers dup / dup_x1 / dup_x2 / dup2 / dup2_x1 / dup2_x2 in javac!
        int idx = 0;
        int prev = ia[idx++] += 5;
        long lprev = la[idx] += 25L;
        double dprev = da[idx] += 0.5;
        box.i += prev;
        box.l += lprev;
        box.d += dprev;
        box.f = 1.25f;
        box.s = "ok";

        int[] copy = new int[4];
        System.arraycopy(ia, 0, copy, 0, 4);
        // Overlapping copy
        System.arraycopy(copy, 1, copy, 0, 3);

        double combined = combineWide(copy[0] + box.i, box.l, box.d, box.f, la[2]);
        return Double.doubleToRawLongBits(combined);
    }

    public static int runImplicitExceptions() {
        int mask = 0;
        try {
            int[] arr = null;
            mask += arr.length;
        } catch (NullPointerException e) {
            mask |= 1;
        }
        try {
            int[] arr = new int[3];
            mask += arr[5];
        } catch (ArrayIndexOutOfBoundsException e) {
            mask |= 2;
        }
        try {
            int z = zero();
            mask += 42 / z;
        } catch (ArithmeticException e) {
            mask |= 4;
        }
        try {
            long z = zeroLong();
            mask += (int) (42L % z);
        } catch (ArithmeticException e) {
            mask |= 8;
        }
        // INT_MIN / -1 must NOT throw ArithmeticException
        int min = Integer.MIN_VALUE;
        int neg1 = -1;
        if ((min / neg1) == Integer.MIN_VALUE && (min % neg1) == 0) {
            mask |= 16;
        }
        long lmin = Long.MIN_VALUE;
        long lneg1 = -1L;
        if ((lmin / lneg1) == Long.MIN_VALUE && (lmin % lneg1) == 0L) {
            mask |= 32;
        }
        // Invalid System.arraycopy bounds must throw
        try {
            int[] a = new int[2];
            int[] b = new int[2];
            System.arraycopy(a, 0, b, 1, 2);
        } catch (ArrayIndexOutOfBoundsException e) {
            mask |= 64;
        }
        return mask;
    }

    private static int zero() {
        return 0;
    }

    private static long zeroLong() {
        return 0L;
    }
}
