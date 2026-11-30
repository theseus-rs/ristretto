public class Test {
    public static void main(String[] args) {
        int[][][] a = new int[2][0][5];
        if (a.length != 2 || a[0].length != 0 || a[1].length != 0) throw new AssertionError("zero dim");
        int[][][] b = new int[0][3][];
        if (b.length != 0) throw new AssertionError("leading zero dim");
        System.out.println("JVMS.6.5.MULTIANEWARRAY.ZERO_LENGTH passed");
    }
}
