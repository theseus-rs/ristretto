import java.lang.invoke.MethodHandles;
import java.lang.invoke.VarHandle;

public class Test {
    static String initialized = "";
    static int mark(String owner) {
        initialized += owner;
        return owner.equals("I") ? 2 : 1;
    }
    public static class Parent { public static int inherited = mark("P"); }
    public static class Child extends Parent { static int child = mark("C"); }
    public interface Contract { int TOKEN = mark("I"); }
    public static class Impl implements Contract { static int impl = mark("X"); }

    public static void main(String[] args) throws ReflectiveOperationException {
        inheritedStatics();
    }

    static void inheritedStatics() throws ReflectiveOperationException {
        VarHandle inherited = MethodHandles.lookup().findStaticVarHandle(Child.class, "inherited", int.class);
        if ((int) inherited.getAndAdd(2) != 1 || Parent.inherited != 3 || !initialized.equals(Runtime.version().feature() < 22 ? "PC" : "P")) {
            throw new AssertionError("initialization or inherited field storage: " + initialized);
        }
        VarHandle constant = MethodHandles.lookup().findStaticVarHandle(Impl.class, "TOKEN", int.class);
        int first = (int) constant.get();
        System.out.println("interface handle first read: " + first + " initialized " + initialized);
        if (constant.isAccessModeSupported(VarHandle.AccessMode.SET) || Contract.TOKEN != 2 || (int) constant.get() != 2) {
            throw new AssertionError("interface constant storage");
        }
    }
}
