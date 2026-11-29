public class Test {
    static class Base { String tag() { return "base"; } }
    static class Sub extends Base { @Override String tag() { return "sub"; } }
    public static void main(String[] args) {
        Base b = new Sub();
        if (!"sub".equals(b.tag())) throw new AssertionError("dynamic dispatch");
        System.out.println("JVMS.2.6.3 passed");
    }
}
