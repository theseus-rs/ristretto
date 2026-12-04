import support.Checks;

public class Test {
    static final StringBuilder dimLog = new StringBuilder();

    static int dim(String tag, int size) {
        dimLog.append(tag);
        return size;
    }

    public static void main(String[] args) {
        // JLS 15.10.2: All dimension expressions evaluate left-to-right BEFORE NegativeArraySizeException.
        dimLog.setLength(0);
        try {
            int[][][] a = new int[dim("1", 2)][dim("2", -1)][dim("3", 4)];
            throw new AssertionError("unreachable " + a.length);
        } catch (NegativeArraySizeException expected) {
        }
        Checks.assertEquals(dimLog.toString(), "123", "all dim exprs evaluated before NegativeArraySizeException");

        // Bounds & null checks
        int[] nums = new int[]{10, 20, 30};
        Checks.assertThrows(ArrayIndexOutOfBoundsException.class, () -> { int x = nums[-1]; }, "neg idx");
        Checks.assertThrows(ArrayIndexOutOfBoundsException.class, () -> { int x = nums[3]; }, "oob idx");
        int[] nullArr = null;
        Checks.assertThrows(NullPointerException.class, () -> { int x = nullArr.length; }, "null length");
        Checks.assertThrows(NullPointerException.class, () -> { int x = nullArr[0]; }, "null load");

        // Clone preserves exact runtime type and is shallow
        String[][] matrix = new String[][]{{"a", "b"}, {"c"}};
        String[][] cloned = matrix.clone();
        Checks.assertTrue(cloned != matrix, "clone distinct");
        Checks.assertTrue(cloned[0] == matrix[0], "clone is shallow");
        Checks.assertEquals(cloned.getClass(), String[][].class, "clone preserves runtime type");

        // ArrayStoreException on covariant reference array
        CharSequence[] cs = new String[2];
        cs[0] = "ok";
        cs[1] = null; // null always allowed
        Checks.assertThrows(ArrayStoreException.class, () -> { cs[1] = new StringBuilder("bad"); }, "ArrayStoreException");

        System.out.println("JLS.10.ARRAYS_SEMANTICS passed");
    }
}
