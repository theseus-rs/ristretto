public class Test {
    public static void main(String[] args) {
        int[][] grid = new int[2][3];
        grid[1][2] = 99;
        if (grid.length != 2 || grid[1].length != 3 || grid[1][2] != 99) throw new AssertionError("arrays");
        System.out.println("JVMS.3.9 passed");
    }
}
