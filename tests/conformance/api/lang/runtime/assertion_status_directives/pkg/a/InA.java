package pkg.a;

public class InA {
    public static boolean checkAssert() {
        try {
            assert false : "in-a";
            return false;
        } catch (AssertionError e) {
            return "in-a".equals(e.getMessage());
        }
    }
}
