import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;

public class Test {
    interface Greeter {
        String greet(String name);
    }

    static class Base implements Greeter {
        String label;

        Base(String label) {
            this.label = label;
        }

        static String join(String a, String b) {
            return a + ":" + b;
        }

        @Override
        public String greet(String name) {
            return "base(" + label + "):" + name;
        }

        String describe() {
            return "base-describe:" + label;
        }
    }

    static class Sub extends Base {
        Sub(String label) {
            super(label);
        }

        @Override
        public String greet(String name) {
            return "sub(" + label + "):" + name;
        }

        @Override
        String describe() {
            return "sub-describe:" + label;
        }

        MethodHandle superDescribeHandle() throws Throwable {
            return MethodHandles.lookup().findSpecial(
                Base.class,
                "describe",
                MethodType.methodType(String.class),
                Sub.class
            );
        }
    }

    public static void main(String[] args) throws Throwable {
        MethodHandles.Lookup lookup = MethodHandles.lookup();

        // invokeStatic
        MethodHandle mhStatic = lookup.findStatic(
            Base.class,
            "join",
            MethodType.methodType(String.class, String.class, String.class)
        );
        System.out.println("static.exact=" + (String) mhStatic.invokeExact("left", "right"));
        System.out.println("static.args=" + mhStatic.invokeWithArguments("a", "b"));

        // invokeVirtual
        MethodHandle mhVirtual = lookup.findVirtual(
            Base.class,
            "describe",
            MethodType.methodType(String.class)
        );
        Base base = new Base("B1");
        Sub sub = new Sub("S1");
        System.out.println("virtual.base=" + (String) mhVirtual.invokeExact(base));
        System.out.println("virtual.sub=" + (String) mhVirtual.invokeExact((Base) sub));
        System.out.println("virtual.args=" + mhVirtual.invokeWithArguments(sub));

        // invokeInterface
        MethodHandle mhInterface = lookup.findVirtual(
            Greeter.class,
            "greet",
            MethodType.methodType(String.class, String.class)
        );
        System.out.println("interface.base=" + (String) mhInterface.invokeExact((Greeter) base, "world"));
        System.out.println("interface.sub=" + (String) mhInterface.invokeExact((Greeter) sub, "world"));
        System.out.println("interface.args=" + mhInterface.invokeWithArguments(sub, "java"));

        // invokeSpecial
        MethodHandle mhSpecial = sub.superDescribeHandle();
        System.out.println("special.exact=" + (String) mhSpecial.invokeExact(sub));
        System.out.println("special.args=" + mhSpecial.invokeWithArguments(sub));

        // getReference (reference field getter)
        MethodHandle mhGetter = lookup.findGetter(Base.class, "label", String.class);
        System.out.println("getter.exact=" + (String) mhGetter.invokeExact(base));
        System.out.println("getter.args=" + mhGetter.invokeWithArguments(sub));
    }
}
