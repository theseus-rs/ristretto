import java.util.Objects;
import support.Checks;

public class Test {
    static Throwable helperFrame() {
        return new IllegalStateException("root-cause");
    }

    public static void main(String[] args) {
        Throwable root = helperFrame();
        RuntimeException outer = new RuntimeException("outer");
        Checks.assertTrue(outer.getCause() == null, "initial cause null");
        Checks.assertTrue(outer.initCause(root) == outer, "initCause returns this");
        Checks.assertTrue(outer.getCause() == root, "cause set");
        Checks.assertThrows(IllegalStateException.class, () -> outer.initCause(new Exception()), "double initCause throws ISE");
        Exception nullCause = new Exception();
        nullCause.initCause(null);
        Checks.assertThrows(IllegalStateException.class, () -> nullCause.initCause(root), "initCause after null throws ISE");

        // Self-causation rejected
        Exception self = new Exception();
        Checks.assertThrows(IllegalArgumentException.class, () -> self.initCause(self), "self cause throws IAE");

        // Suppressed exceptions
        Exception sup1 = new Exception("s1");
        Exception sup2 = new Exception("s2");
        outer.addSuppressed(sup1);
        outer.addSuppressed(sup2);
        Checks.assertEquals(outer.getSuppressed().length, 2, "suppressed count");
        Checks.assertTrue(outer.getSuppressed()[0] == sup1 && outer.getSuppressed()[1] == sup2, "suppressed order");
        Checks.assertThrows(IllegalArgumentException.class, () -> outer.addSuppressed(outer), "self suppressed throws IAE");
        Checks.assertThrows(NullPointerException.class, () -> outer.addSuppressed(null), "null suppressed throws NPE");

        // Stack trace inspection
        StackTraceElement[] trace = root.getStackTrace();
        Checks.assertTrue(trace.length >= 2, "stack trace non-empty");
        Checks.assertEquals(trace[0].getMethodName(), "helperFrame", "top frame method");
        Checks.assertEquals(trace[1].getMethodName(), "main", "caller frame method");
        Checks.assertTrue(trace[0].getLineNumber() > 0, "line number present");

        // Custom setStackTrace
        StackTraceElement synthetic = new StackTraceElement("FakeClass", "fakeMethod", "Fake.java", 42);
        outer.setStackTrace(new StackTraceElement[]{synthetic});
        Checks.assertEquals(outer.getStackTrace().length, 1, "custom stack trace length");
        Checks.assertEquals(outer.getStackTrace()[0].getMethodName(), "fakeMethod", "custom stack trace frame");

        // Objects helpers
        Checks.assertTrue(Objects.equals(null, null), "Objects.equals null");
        Checks.assertTrue(Objects.deepEquals(new int[]{1, 2}, new int[]{1, 2}), "Objects.deepEquals");
        Checks.assertThrows(NullPointerException.class, () -> Objects.requireNonNull(null, "msg"), "requireNonNull");

        System.out.println("API.LANG.THROWABLE_STACKTRACE passed");
    }
}
