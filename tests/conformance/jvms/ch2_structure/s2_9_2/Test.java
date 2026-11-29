public class Test {
    static final StringBuilder LOG = new StringBuilder();
    static class Target {
        static int a = step("a", 1);
        static { LOG.append("blk;"); }
        static int b = step("b", 2);
        static int step(String tag, int v) { LOG.append(tag).append(';'); return v; }
    }
    public static void main(String[] args) {
        if (Target.a + Target.b != 3 || !"a;blk;b;".equals(LOG.toString())) {
            throw new AssertionError("clinit order: " + LOG);
        }
        System.out.println("JVMS.2.9.2 passed");
    }
}
