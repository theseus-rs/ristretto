import support.Checks;

public class Test {
    interface BaseIface {
        private String secret() {
            return "iface-private";
        }

        default String callPrivate() {
            return secret();
        }
    }

    static class Impl implements BaseIface {
        public String secret() {
            return "impl-public";
        }
    }

    public static void main(String[] args) {
        Impl impl = new Impl();
        // BaseIface.callPrivate() uses invokespecial to BaseIface.secret(), never dispatching to Impl.secret().
        Checks.assertEquals(impl.callPrivate(), "iface-private", "private interface method cannot be overridden");
        Checks.assertEquals(impl.secret(), "impl-public", "impl public method is independent");
        for (int i = 0; i < 3000; i++) {
            Checks.assertEquals(impl.callPrivate(), "iface-private", "JIT private interface dispatch");
        }
        System.out.println("JVMS.5.4.6.PRIVATE_INTERFACE_NON_OVERRIDE passed");
    }
}
