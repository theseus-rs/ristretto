import java.util.*;
public class Test {
    static final List<String> ORDER = new ArrayList<String>();
    static String record(String name) { ORDER.add(name); return name; }
    interface PlainSuper { String MARK = record("PlainSuper"); }
    interface DefaultGrand { String MARK = record("DefaultGrand"); default int grand() { return 1; } }
    interface PlainSub extends DefaultGrand { String MARK = record("PlainSub"); }
    interface DefaultSecond { String MARK = record("DefaultSecond"); default int second() { return 2; } }
    static class SuperClass { static { record("SuperClass"); } }
    static class SubClass extends SuperClass implements PlainSuper, PlainSub, DefaultSecond {
        static { record("SubClass"); }
    }
    public static void main(String[] args) {
        new SubClass();
        List<String> expected = Arrays.asList("SuperClass", "DefaultGrand", "DefaultSecond", "SubClass");
        if (!expected.equals(ORDER)) throw new AssertionError("order: " + ORDER);
        System.out.println("JVMS.5.5.DEFAULT_INTERFACES passed");
    }
}
