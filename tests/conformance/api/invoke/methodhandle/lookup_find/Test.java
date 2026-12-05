import java.lang.invoke.*;
public class Test {
    public static int sf = 3;
    public int f = 5;
    public Test(int f) { this.f = f; }
    public static int add(int a, int b) { return a + b; }
    public int mul(int k) { return f * k; }
    interface Label {
        default String label() { return "interface"; }
    }
    static class Grandparent { String name() { return "grandparent"; } }
    static class Parent extends Grandparent { @Override String name() { return "parent"; } }
    static class Child extends Parent implements Label {
        @Override String name() { return "child"; }
        @Override public String label() { return "child label"; }

        static void checkSpecialDispatch() throws Throwable {
            Child receiver = new Child();
            MethodType type = MethodType.methodType(String.class);
            MethodHandles.Lookup lookup = MethodHandles.lookup();
            MethodHandle parent = lookup.findSpecial(Grandparent.class, "name", type, Child.class);
            MethodHandle iface = lookup.findSpecial(Label.class, "label", type, Child.class);
            if (!"parent".equals((String) parent.invokeExact(receiver)))
                throw new AssertionError("super invocation skipped the direct parent");
            if (!"interface".equals((String) iface.invokeExact(receiver)))
                throw new AssertionError("interface default dispatch");
            if (lookup.revealDirect(parent).getReferenceKind() != MethodHandleInfo.REF_invokeSpecial)
                throw new AssertionError("reference kind");
            try {
                String ignored = (String) iface.invokeExact((Child) null);
                throw new AssertionError("null receiver returned " + ignored);
            } catch (NullPointerException expected) {
                // A special invocation has the same null check as an instance invocation.
            }
        }
    }

    public static void main(String[] args) throws Throwable {
        Child.checkSpecialDispatch();
        MethodHandles.Lookup l = MethodHandles.lookup();
        MethodHandle hStatic = l.findStatic(Test.class, "add", MethodType.methodType(int.class, int.class, int.class));
        MethodHandle hCtor = l.findConstructor(Test.class, MethodType.methodType(void.class, int.class));
        MethodHandle hVirt = l.findVirtual(Test.class, "mul", MethodType.methodType(int.class, int.class));
        MethodHandle hGet = l.findGetter(Test.class, "f", int.class);
        MethodHandle hSet = l.findSetter(Test.class, "f", int.class);
        MethodHandle hSGet = l.findStaticGetter(Test.class, "sf", int.class);
        MethodHandle hSSet = l.findStaticSetter(Test.class, "sf", int.class);
        Test obj = (Test) hCtor.invokeExact(7);
        hSet.invokeExact(obj, 9);
        hSSet.invokeExact(11);
        if ((int) hStatic.invokeExact(2, 3) != 5 || (int) hGet.invokeExact(obj) != 9
                || (int) hVirt.invokeExact(obj, 4) != 36 || (int) hSGet.invokeExact() != 11) {
            throw new AssertionError("lookup find");
        }
        System.out.println("API.INVOKE.LOOKUP_FIND passed");
    }
}
