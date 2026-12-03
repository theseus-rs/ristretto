import support.Checks;

public class Test {
    static boolean classInited = false;
    static boolean ifaceInited = false;

    static class ConstClass {
        static final int COMPILE_CONST = 42;
        static final String STRING_CONST = "hello";
        static final int RUNTIME_CONST = Integer.valueOf(99);
        static {
            classInited = true;
        }
    }

    interface ConstIface {
        int IFACE_CONST = 7;
        int IFACE_RUNTIME = initIface();

        static int initIface() {
            ifaceInited = true;
            return 88;
        }
    }

    public static void main(String[] args) {
        int a = ConstClass.COMPILE_CONST;
        String s = ConstClass.STRING_CONST;
        int b = ConstIface.IFACE_CONST;
        Checks.assertEquals(a, 42, "class const");
        Checks.assertEquals(s, "hello", "string const");
        Checks.assertEquals(b, 7, "iface const");
        Checks.assertFalse(classInited, "compile-time constant access must not initialize class");
        Checks.assertFalse(ifaceInited, "compile-time constant access must not initialize interface");

        int r1 = ConstClass.RUNTIME_CONST;
        Checks.assertEquals(r1, 99, "runtime const");
        Checks.assertTrue(classInited, "non-constant static field access must initialize class");

        int r2 = ConstIface.IFACE_RUNTIME;
        Checks.assertEquals(r2, 88, "iface runtime const");
        Checks.assertTrue(ifaceInited, "non-constant interface field access must initialize interface");

        System.out.println("JVMS.5.5.INTERFACE_CONST_NO_INIT passed");
    }
}
