package pkg.a.sub;

public class EnabledClass {
    public static class Inner {
        public static boolean checkAssert() {
            try {
                assert false : "inner";
                return false;
            } catch (AssertionError e) {
                return "inner".equals(e.getMessage());
            }
        }
    }

    public static boolean checkAssert() {
        try {
            assert false : "enabled";
            return false;
        } catch (AssertionError e) {
            return "enabled".equals(e.getMessage());
        }
    }
}
