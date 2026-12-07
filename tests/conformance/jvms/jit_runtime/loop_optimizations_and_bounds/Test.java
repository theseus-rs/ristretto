public class Test {
    private static int sumStrideWrap(int start, int limit, int step) {
        int acc = 0;
        int count = 0;
        for (int i = start; i < limit && count < 20; i += step) {
            acc = acc * 31 + i;
            count++;
        }
        return acc;
    }

    private static int checkedAccess(int[] arr, int offset, int len) {
        int sum = 0;
        for (int i = 0; i < len; i++) {
            sum += arr[offset + i];
        }
        return sum;
    }

    private static int nestedHoist(int[] arr, int factor) {
        int total = 0;
        for (int i = 0; i < arr.length; i++) {
            int inv = (factor * 7) ^ 0x5A;
            for (int j = 0; j < 4; j++) {
                total += (arr[i] + inv) ^ j;
            }
        }
        return total;
    }

    public static void main(String[] args) {
        int[] data = new int[64];
        for (int i = 0; i < data.length; i++) {
            data[i] = i * 3 - 17;
        }
        int wrapRes = 0;
        int hoistRes = 0;
        int oobCount = 0;
        for (int iter = 0; iter < 5000; iter++) {
            wrapRes ^= sumStrideWrap(Integer.MAX_VALUE - 10, Integer.MAX_VALUE, 3);
            hoistRes ^= nestedHoist(data, iter & 15);
            int s = checkedAccess(data, 4, 60);
            if (s != 5010) {
                throw new AssertionError("unexpected sum: " + s);
            }
            if ((iter & 255) == 0) {
                try {
                    checkedAccess(data, 60, 5);
                } catch (ArrayIndexOutOfBoundsException e) {
                    oobCount++;
                }
            }
        }
        System.out.println("WRAP:" + wrapRes);
        System.out.println("HOIST:" + hoistRes);
        System.out.println("OOB:" + oobCount);
    }
}
