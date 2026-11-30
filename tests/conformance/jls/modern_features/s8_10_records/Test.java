public class Test {
    record Point(int x, int y) {
        Point { if (x < 0) throw new IllegalArgumentException("neg"); }
    }
    public static void main(String[] args) {
        Point p1 = new Point(3, 4), p2 = new Point(3, 4);
        if (!p1.equals(p2) || p1.hashCode() != p2.hashCode() || !"Point[x=3, y=4]".equals(p1.toString())) {
            throw new AssertionError("record ObjectMethods: " + p1);
        }
        if (!Point.class.isRecord() || Point.class.getRecordComponents().length != 2) throw new AssertionError("reflection");
        try { new Point(-1, 0); throw new AssertionError("compact ctor"); } catch (IllegalArgumentException expected) {}
        System.out.println("JLS.8.10.RECORDS passed");
    }
}
