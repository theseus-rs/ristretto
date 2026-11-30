import java.util.Arrays;
public class Test {
    public static void main(String[] args) {
        int[] a = {1, 2, 3, 4, 5};
        System.arraycopy(a, 0, a, 2, 3); // overlapping right shift -> {1, 2, 1, 2, 3}
        if (!Arrays.equals(a, new int[]{1, 2, 1, 2, 3})) throw new AssertionError("right overlap");
        System.arraycopy(a, 2, a, 0, 3); // overlapping left shift -> {1, 2, 3, 2, 3}
        if (!Arrays.equals(a, new int[]{1, 2, 3, 2, 3})) throw new AssertionError("left overlap");
        Object[] src = {"ok", Integer.valueOf(7)};
        String[] dst = new String[2];
        try {
            System.arraycopy(src, 0, dst, 0, 2);
            throw new AssertionError("expected ArrayStoreException");
        } catch (ArrayStoreException expected) {
            if (!"ok".equals(dst[0])) throw new AssertionError("prefix before failing element");
        }
        System.out.println("API.LANG.SYSTEM_ARRAYCOPY passed");
    }
}
