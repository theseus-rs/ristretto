public class Test {
    static class Point { final int x, y; Point(int x, int y) { this.x = x; this.y = y; } }
    public static void main(String[] args) {
        Point p = new Point(3, 4);
        if (p.x != 3 || p.y != 4) throw new AssertionError("object creation");
        System.out.println("JVMS.3.8 passed");
    }
}
