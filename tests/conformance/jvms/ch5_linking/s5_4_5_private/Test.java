public class Test {
    static class PrivateBase {
        private String tag() { return "base-private"; }
        String callOwnTag() { return tag(); }
    }
    static class PrivateSub extends PrivateBase {
        public String tag() { return "sub-public"; }
    }
    public static void main(String[] args) {
        PrivateSub sub = new PrivateSub();
        if (!"base-private".equals(sub.callOwnTag()) || !"sub-public".equals(sub.tag())) {
            throw new AssertionError("private method overridden");
        }
        System.out.println("JVMS.5.4.5.PRIVATE passed");
    }
}
