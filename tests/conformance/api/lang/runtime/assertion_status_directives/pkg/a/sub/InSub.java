package pkg.a.sub;

public class InSub {
    public static boolean checkAssert() {
        try {
            assert false : "in-sub";
            return false;
        } catch (AssertionError e) {
            return true;
        }
    }
}
