import support.Checks;

public class Test {
    static class SubEx extends RuntimeException {}

    static int dispatchExceptions(int mode) {
        int trace = 0;
        try {
            trace += 1;
            if (mode == 0) {
                throw new SubEx();
            } else if (mode == 1) {
                throw new RuntimeException("parent");
            } else if (mode == 2) {
                RuntimeException n = null;
                throw n;
            } else if (mode == 3) {
                try {
                    throw new IllegalArgumentException("inner");
                } finally {
                    trace += 100;
                }
            }
        } catch (SubEx e) {
            trace += 10;
        } catch (NullPointerException e) {
            trace += 20;
        } catch (IllegalArgumentException e) {
            trace += 30;
        } catch (RuntimeException e) {
            trace += 40;
        } finally {
            trace += 1000;
        }
        return trace;
    }

    static int finallyOverridesReturn(int x) {
        try {
            if (x > 0) return x;
            throw new IllegalStateException("neg");
        } finally {
            if (x == 0) return 999;
        }
    }

    public static void main(String[] args) {
        for (int i = 0; i < 3000; i++) {
            Checks.assertEquals(dispatchExceptions(0), 1011, "first matching handler SubEx");
            Checks.assertEquals(dispatchExceptions(1), 1041, "parent RuntimeException handler");
            Checks.assertEquals(dispatchExceptions(2), 1021, "athrow null produces NPE");
            Checks.assertEquals(dispatchExceptions(3), 1131, "inner finally before outer catch");
            Checks.assertEquals(finallyOverridesReturn(5), 5, "normal return");
            Checks.assertEquals(finallyOverridesReturn(0), 999, "finally overrides abrupt throw");
        }
        System.out.println("JVMS.6.5.EXCEPTION_TABLE_ORDER_OSR passed");
    }
}
