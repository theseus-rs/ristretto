import java.lang.reflect.Array;
public class Test {
    public static void main(String[] args) {
        Object a = Array.newInstance(int.class, 3);
        Array.setInt(a, 1, 77);
        if (Array.getLength(a) != 3 || Array.getInt(a, 1) != 77 || Array.getLong(a, 1) != 77L) throw new AssertionError("1D");
        int[][] m = (int[][]) Array.newInstance(int.class, 2, 4);
        if (m.length != 2 || m[0].length != 4) throw new AssertionError("multi-D");
        try { Array.getInt(a, 9); throw new AssertionError("expected AIOOBE"); }
        catch (ArrayIndexOutOfBoundsException expected) {}
        System.out.println("API.REFLECT.ARRAY_API passed");
    }
}
