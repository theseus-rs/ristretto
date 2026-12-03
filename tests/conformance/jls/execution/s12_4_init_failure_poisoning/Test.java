import support.Checks;

public class Test {
    static class RuntimeFail {
        static int x = fail();
        static int fail() {
            throw new IllegalStateException("boom");
        }
    }

    static class DirectErrorFail {
        static int x = fail();
        static int fail() {
            throw new AssertionError("direct-error");
        }
    }

    static class BadParent {
        static int p = fail();
        static int fail() {
            throw new RuntimeException("parent-fail");
        }
    }

    static class ChildOfBadParent extends BadParent {
        static boolean childRan = false;
        static {
            childRan = true;
        }
    }

    public static void main(String[] args) {
        try {
            int v = RuntimeFail.x;
            throw new AssertionError("should fail: " + v);
        } catch (ExceptionInInitializerError e) {
            Checks.assertTrue(e.getCause() instanceof IllegalStateException, "wrapped cause");
        }
        try {
            int v = RuntimeFail.x;
            throw new AssertionError("should throw NCDFE: " + v);
        } catch (NoClassDefFoundError expected) {
        }

        try {
            int v = DirectErrorFail.x;
            throw new AssertionError("should throw AssertionError: " + v);
        } catch (AssertionError e) {
            Checks.assertEquals(e.getMessage(), "direct-error", "Error propagated directly");
        }
        try {
            int v = DirectErrorFail.x;
            throw new AssertionError("should throw NCDFE: " + v);
        } catch (NoClassDefFoundError expected) {
        }

        try {
            new ChildOfBadParent();
            throw new AssertionError("should fail parent init");
        } catch (ExceptionInInitializerError expected) {
        }
        try {
            new ChildOfBadParent();
            throw new AssertionError("should throw NCDFE for poisoned child/parent");
        } catch (NoClassDefFoundError expected) {
        }
        System.out.println("JLS.12.4.INIT_FAILURE_POISONING passed");
    }
}
