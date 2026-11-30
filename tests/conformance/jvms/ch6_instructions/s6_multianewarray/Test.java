public class Test {
    public static void main(String[] args) {
        int[][][] arr = new int[2][3][];
        if (arr.length != 2 || arr[0].length != 3 || arr[0][0] != null || arr[1][2] != null) {
            throw new AssertionError("partial multianewarray");
        }
        System.out.println("JVMS.6.MULTIANEWARRAY passed");
    }
}
