import java.util.ArrayList;
import java.util.List;
import support.Checks;

public class Test {
    static final List<String> log = new ArrayList<String>();

    static int record(String tag) {
        log.add(tag);
        return log.size();
    }

    interface NoDefaultIface {
        int X = record("NoDefaultIface");
    }

    interface SuperDefaultIface {
        int Y = record("SuperDefaultIface");
        default void d1() {}
    }

    interface SubDefaultIface extends SuperDefaultIface {
        int Z = record("SubDefaultIface");
        default void d2() {}
    }

    static class Parent implements NoDefaultIface {
        static int P = record("Parent");
    }

    static class Child extends Parent implements SubDefaultIface {
        static int C = record("Child");
    }

    public static void main(String[] args) {
        new Child();
        // Per JLS 12.4.2: Parent initializes first, then superinterfaces declaring default methods
        // (SuperDefaultIface -> SubDefaultIface), then Child. NoDefaultIface MUST NOT initialize!
        Checks.assertEquals(log.toString(), "[Parent, SuperDefaultIface, SubDefaultIface, Child]", "init order");
        System.out.println("JLS.12.4.SUPER_AND_DEFAULT_INIT_ORDER passed");
    }
}
