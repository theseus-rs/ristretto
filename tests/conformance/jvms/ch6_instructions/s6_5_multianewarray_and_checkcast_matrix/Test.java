import java.io.Serializable;
import support.Checks;

public class Test {
    interface Tag {}
    static class ImplA implements Tag {}
    static class ImplB implements Tag {}

    static void checkArraySubtyping(Object obj) {
        Checks.assertTrue(obj instanceof Object[], "Object[]");
        Checks.assertTrue(obj instanceof Cloneable, "Cloneable");
        Checks.assertTrue(obj instanceof Serializable, "Serializable");
        Tag[][] casted = (Tag[][]) obj;
        Checks.assertEquals(casted.length, 2, "outer len");
    }

    public static void main(String[] args) {
        for (int i = 0; i < 2000; i++) {
            int[][][] zero = new int[2][0][5];
            Checks.assertEquals(zero.length, 2, "dim0");
            Checks.assertEquals(zero[0].length, 0, "dim1 zero");

            Tag[][] tags = new ImplA[2][3];
            checkArraySubtyping(tags);

            Object[] covariant = new String[2];
            covariant[0] = "ok";
            try {
                covariant[1] = Integer.valueOf(1);
                throw new AssertionError("expected ArrayStoreException");
            } catch (ArrayStoreException expected) {
            }

            try {
                int[][] bad = new int[2][-1];
                throw new AssertionError("expected NegativeArraySizeException: " + bad.length);
            } catch (NegativeArraySizeException expected) {
            }

            Checks.assertFalse((Object) new int[1] instanceof Object[], "int[] is not Object[]");
            Checks.assertTrue((Object) new int[1][1] instanceof Object[], "int[][] IS Object[]");
            Checks.assertTrue((Object) new int[1] instanceof Cloneable, "int[] is Cloneable");
            Checks.assertTrue((Object) new int[1] instanceof Serializable, "int[] is Serializable");
        }
        System.out.println("JVMS.6.5.MULTIANEWARRAY_AND_CHECKCAST_MATRIX passed");
    }
}
