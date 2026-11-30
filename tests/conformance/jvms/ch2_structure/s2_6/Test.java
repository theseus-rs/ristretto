import java.util.Arrays;
public class Test {
    static void mergeSort(int[] a, int lo, int hi) {
        if (hi - lo <= 1) return;
        int mid = (lo + hi) >>> 1;
        mergeSort(a, lo, mid);
        mergeSort(a, mid, hi);
        int[] tmp = new int[hi - lo];
        int i = lo, j = mid, k = 0;
        while (i < mid && j < hi) tmp[k++] = (a[i] <= a[j]) ? a[i++] : a[j++];
        while (i < mid) tmp[k++] = a[i++];
        while (j < hi) tmp[k++] = a[j++];
        System.arraycopy(tmp, 0, a, lo, tmp.length);
    }
    public static void main(String[] args) {
        int[] data = {9, 1, 7, 3, 8, 2, 6, 4, 5, 0};
        mergeSort(data, 0, data.length);
        if (!Arrays.equals(data, new int[]{0, 1, 2, 3, 4, 5, 6, 7, 8, 9})) {
            throw new AssertionError("frame isolation failed: " + Arrays.toString(data));
        }
        System.out.println("JVMS.2.6 passed");
    }
}
