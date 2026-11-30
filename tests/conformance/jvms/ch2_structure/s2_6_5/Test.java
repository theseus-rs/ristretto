public class Test {
    static int boom() { throw new IllegalStateException("abrupt"); }
    public static void main(String[] args) {
        boolean caught = false;
        try {
            int ignored = boom();
            throw new AssertionError("unexpected normal return: " + ignored);
        } catch (IllegalStateException e) {
            caught = "abrupt".equals(e.getMessage());
        }
        if (!caught) throw new AssertionError("abrupt completion handler missed");
        System.out.println("JVMS.2.6.5 passed");
    }
}
