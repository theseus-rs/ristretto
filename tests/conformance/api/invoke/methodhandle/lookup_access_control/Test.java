import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;

public class Test {
    public static class SecretHolder {
        private static int hiddenValue() {
            return 77;
        }
        public static int publicValue() {
            return 11;
        }
    }

    public static void main(String[] args) throws Throwable {
        MethodHandles.Lookup full = MethodHandles.lookup();
        MethodHandles.Lookup pubOnly = full.dropLookupMode(MethodHandles.Lookup.PRIVATE)
                .dropLookupMode(MethodHandles.Lookup.PACKAGE)
                .dropLookupMode(MethodHandles.Lookup.PROTECTED);

        MethodHandle mhPub = pubOnly.findStatic(SecretHolder.class, "publicValue", MethodType.methodType(int.class));
        System.out.println("PUB:" + (int) mhPub.invokeExact());

        try {
            pubOnly.findStatic(SecretHolder.class, "hiddenValue", MethodType.methodType(int.class));
            System.out.println("PRIV_VIA_PUB:UNEXPECTED_OK");
        } catch (IllegalAccessException e) {
            System.out.println("PRIV_VIA_PUB:IAE");
        }

        MethodHandles.Lookup priv = MethodHandles.privateLookupIn(SecretHolder.class, full);
        MethodHandle mhPriv = priv.findStatic(SecretHolder.class, "hiddenValue", MethodType.methodType(int.class));
        System.out.println("PRIV_OK:" + (int) mhPriv.invokeExact());

        // Public lookup cannot privateLookupIn java.lang.String (different closed module)
        try {
            MethodHandles.privateLookupIn(String.class, full);
            System.out.println("STRING_PRIV:UNEXPECTED_OK");
        } catch (IllegalAccessException e) {
            System.out.println("STRING_PRIV:IAE");
        }
    }
}
