import java.util.ArrayList;
import java.util.List;
import support.Checks;

public class Test {
    static final List<String> closed = new ArrayList<String>();

    static class Res implements AutoCloseable {
        final String name;
        final boolean throwOnClose;

        Res(String name, boolean throwOnClose) {
            this.name = name;
            this.throwOnClose = throwOnClose;
        }

        @Override
        public void close() {
            closed.add(name);
            if (throwOnClose) {
                throw new IllegalStateException("close:" + name);
            }
        }
    }

    public static void main(String[] args) {
        closed.clear();
        try (Res r1 = new Res("1", true); Res rNull = null; Res r2 = new Res("2", true)) {
            throw new IllegalArgumentException("body");
        } catch (IllegalArgumentException e) {
            Checks.assertEquals(e.getMessage(), "body", "primary exception");
            Throwable[] sup = e.getSuppressed();
            Checks.assertEquals(sup.length, 2, "two suppressed close exceptions");
            Checks.assertEquals(sup[0].getMessage(), "close:2", "first suppressed is reverse order r2");
            Checks.assertEquals(sup[1].getMessage(), "close:1", "second suppressed is r1");
        }
        Checks.assertEquals(closed.toString(), "[2, 1]", "reverse close order skipping null");

        // When body completes normally, first close exception becomes primary, second suppressed:
        closed.clear();
        try (Res r1 = new Res("A", true); Res r2 = new Res("B", true)) {
            // normal body
        } catch (IllegalStateException e) {
            Checks.assertEquals(e.getMessage(), "close:B", "B is primary");
            Checks.assertEquals(e.getSuppressed().length, 1, "A is suppressed");
            Checks.assertEquals(e.getSuppressed()[0].getMessage(), "close:A", "A message");
        }
        Checks.assertEquals(closed.toString(), "[B, A]", "normal body close order");

        System.out.println("JLS.14.20.TRY_CATCH_FINALLY_SUPPRESSED passed");
    }
}
