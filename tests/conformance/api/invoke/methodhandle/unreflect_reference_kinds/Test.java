import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandleInfo;
import java.lang.invoke.MethodHandles;
import java.lang.reflect.Constructor;
import java.lang.reflect.Method;

public class Test {
    public interface Greeter {
        String abstractGreet();

        default String defaultGreet() {
            return "default-hi";
        }

        static String staticGreet() {
            return "iface-static";
        }
    }

    public static class Impl implements Greeter {
        @Override
        public String abstractGreet() {
            return "impl-abstract";
        }

        public String virtualMethod() {
            return "virtual-ok";
        }

        public final String finalMethod() {
            return "final-ok";
        }

        private String privateInstance() {
            return "private-inst";
        }

        public static String publicStatic() {
            return "public-static";
        }

        private static String privateStatic() {
            return "private-static";
        }

        static void verify() throws Throwable {
            MethodHandles.Lookup lookup = MethodHandles.lookup();
            Impl sub = new SubImpl();

            check(lookup, "unreflect", Impl.class.getDeclaredMethod("publicStatic"),
                    lookup.unreflect(Impl.class.getDeclaredMethod("publicStatic")),
                    MethodHandleInfo.REF_invokeStatic, new Object[0], "public-static");
            check(lookup, "unreflect", Impl.class.getDeclaredMethod("privateStatic"),
                    lookup.unreflect(Impl.class.getDeclaredMethod("privateStatic")),
                    MethodHandleInfo.REF_invokeStatic, new Object[0], "private-static");
            check(lookup, "unreflect", Impl.class.getDeclaredMethod("virtualMethod"),
                    lookup.unreflect(Impl.class.getDeclaredMethod("virtualMethod")),
                    MethodHandleInfo.REF_invokeVirtual, new Object[] {sub}, "sub-virtual");
            check(lookup, "unreflect", Impl.class.getDeclaredMethod("finalMethod"),
                    lookup.unreflect(Impl.class.getDeclaredMethod("finalMethod")),
                    MethodHandleInfo.REF_invokeVirtual, new Object[] {sub}, "final-ok");
            // Per Lookup.revealDirect Javadoc, unreflect() on a private instance method reveals
            // REF_invokeVirtual while dispatching non-virtually to Impl.privateInstance (not SubImpl).
            check(lookup, "unreflect", Impl.class.getDeclaredMethod("privateInstance"),
                    lookup.unreflect(Impl.class.getDeclaredMethod("privateInstance")),
                    MethodHandleInfo.REF_invokeVirtual, new Object[] {sub}, "private-inst");
            check(lookup, "unreflectSpecial", Impl.class.getDeclaredMethod("privateInstance"),
                    lookup.unreflectSpecial(Impl.class.getDeclaredMethod("privateInstance"), Impl.class),
                    MethodHandleInfo.REF_invokeSpecial, new Object[] {sub}, "private-inst");
            check(lookup, "unreflectSpecial", Impl.class.getDeclaredMethod("virtualMethod"),
                    lookup.unreflectSpecial(Impl.class.getDeclaredMethod("virtualMethod"), Impl.class),
                    MethodHandleInfo.REF_invokeSpecial, new Object[] {sub}, "virtual-ok");
            check(lookup, "unreflect", Greeter.class.getDeclaredMethod("abstractGreet"),
                    lookup.unreflect(Greeter.class.getDeclaredMethod("abstractGreet")),
                    MethodHandleInfo.REF_invokeInterface, new Object[] {sub}, "impl-abstract");
            check(lookup, "unreflect", Greeter.class.getDeclaredMethod("defaultGreet"),
                    lookup.unreflect(Greeter.class.getDeclaredMethod("defaultGreet")),
                    MethodHandleInfo.REF_invokeInterface, new Object[] {sub}, "sub-default");
            check(lookup, "unreflectSpecial", Greeter.class.getDeclaredMethod("defaultGreet"),
                    lookup.unreflectSpecial(Greeter.class.getDeclaredMethod("defaultGreet"), Impl.class),
                    MethodHandleInfo.REF_invokeSpecial, new Object[] {sub}, "default-hi");
            check(lookup, "unreflect", Greeter.class.getDeclaredMethod("staticGreet"),
                    lookup.unreflect(Greeter.class.getDeclaredMethod("staticGreet")),
                    MethodHandleInfo.REF_invokeStatic, new Object[0], "iface-static");

            Constructor<Impl> ctor = Impl.class.getDeclaredConstructor();
            MethodHandle ctorMh = lookup.unreflectConstructor(ctor);
            MethodHandleInfo ctorInfo = lookup.revealDirect(ctorMh);
            int ctorKind = ctorInfo.getReferenceKind();
            Object created = ctorMh.invokeWithArguments();
            System.out.println("unreflectConstructor:Impl.<init>:kind="
                    + MethodHandleInfo.referenceKindToString(ctorKind)
                    + ":isImpl=" + (created instanceof Impl));
            if (ctorKind != MethodHandleInfo.REF_newInvokeSpecial || !(created instanceof Impl)) {
                throw new AssertionError("Mismatch for constructor: kind=" + ctorKind);
            }
        }

        private static void check(
                MethodHandles.Lookup lookup,
                String mode,
                Method method,
                MethodHandle mh,
                int expectedKind,
                Object[] args,
                String expectedResult) throws Throwable {
            MethodHandleInfo info = lookup.revealDirect(mh);
            int actualKind = info.getReferenceKind();
            String result = (String) mh.invokeWithArguments(args);
            System.out.println(mode + ":" + method.getDeclaringClass().getSimpleName() + "." + method.getName()
                    + ":kind=" + MethodHandleInfo.referenceKindToString(actualKind)
                    + ":match=" + (actualKind == expectedKind)
                    + ":val=" + result);
            if (actualKind != expectedKind || !expectedResult.equals(result)) {
                throw new AssertionError("Mismatch for " + mode + " " + method
                        + ": kind=" + actualKind + " (expected " + expectedKind + "), val=" + result);
            }
        }
    }

    public static class SubImpl extends Impl {
        @Override
        public String virtualMethod() {
            return "sub-virtual";
        }

        @Override
        public String defaultGreet() {
            return "sub-default";
        }

        @SuppressWarnings("unused")
        private String privateInstance() {
            return "sub-private";
        }
    }

    public static void main(String[] args) throws Throwable {
        Impl.verify();
    }
}
