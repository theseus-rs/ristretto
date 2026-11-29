public class Test {
    static final StringBuilder LOG = new StringBuilder();
    static class Parent { Parent() { LOG.append("P;"); } }
    static class Child extends Parent { Child() { LOG.append("C;"); } }
    public static void main(String[] args) {
        new Child();
        if (!"P;C;".equals(LOG.toString())) throw new AssertionError("init order: " + LOG);
        System.out.println("JVMS.2.9.1 passed");
    }
}
