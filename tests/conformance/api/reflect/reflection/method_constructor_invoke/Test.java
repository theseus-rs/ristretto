import java.lang.reflect.*;
public class Test {
    static abstract class Abs {}
    public final int v;
    public Test(int v) { this.v = v; }
    public static int add(int a, long b) { return a + (int) b; }
    public static void fail() { throw new IllegalStateException("boom"); }
    public static void main(String[] args) throws Exception {
        Test obj = Test.class.getConstructor(int.class).newInstance(12);
        if (obj.v != 12) throw new AssertionError("ctor");
        if (!Integer.valueOf(15).equals(Test.class.getMethod("add", int.class, long.class).invoke(null, 5, 10L))) {
            throw new AssertionError("primitive invoke");
        }
        try {
            Test.class.getMethod("fail").invoke(null);
            throw new AssertionError("expected ITE");
        } catch (InvocationTargetException e) {
            if (!(e.getCause() instanceof IllegalStateException)) throw new AssertionError(e.getCause());
        }
        try { Abs.class.getDeclaredConstructor().newInstance(); throw new AssertionError("abstract"); }
        catch (InstantiationException expected) {}
        System.out.println("API.REFLECT.METHOD_CONSTRUCTOR_INVOKE passed");
    }
}
