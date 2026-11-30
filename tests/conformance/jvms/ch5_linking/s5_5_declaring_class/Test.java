public class Test {
    static final StringBuilder LOG = new StringBuilder();
    static class Parent { static int val = 10; static { LOG.append("P;"); } }
    static class Child extends Parent { static { LOG.append("C;"); } }
    public static void main(String[] args) {
        if (Child.val != 10 || !"P;".equals(LOG.toString())) {
            throw new AssertionError("declaring class init: " + LOG);
        }
        System.out.println("JVMS.5.5.DECLARING_CLASS passed");
    }
}
