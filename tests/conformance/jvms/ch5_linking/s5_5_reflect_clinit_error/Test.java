import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.lang.reflect.Method;

public class Test {
    static class BadMethodInit {
        static {
            if (true) {
                throw new IllegalStateException("method-clinit");
            }
        }
        public static void ping() {}
    }

    static class BadFieldInit {
        public static int value = 1;
        static {
            if (true) {
                throw new IllegalArgumentException("field-clinit");
            }
        }
    }

    static class BadCtorInit {
        static {
            if (true) {
                throw new ArithmeticException("ctor-clinit");
            }
        }
        public BadCtorInit() {}
    }

    public static void main(String[] args) throws Exception {
        Method m = BadMethodInit.class.getDeclaredMethod("ping");
        try {
            m.invoke(null);
            System.out.println("METHOD_1:UNEXPECTED_OK");
        } catch (Throwable t) {
            System.out.println("METHOD_1:" + t.getClass().getName());
        }
        try {
            m.invoke(null);
            System.out.println("METHOD_2:UNEXPECTED_OK");
        } catch (Throwable t) {
            System.out.println("METHOD_2:" + t.getClass().getName());
        }

        Field f = BadFieldInit.class.getDeclaredField("value");
        try {
            f.getInt(null);
            System.out.println("FIELD_1:UNEXPECTED_OK");
        } catch (Throwable t) {
            System.out.println("FIELD_1:" + t.getClass().getName());
        }
        try {
            f.getInt(null);
            System.out.println("FIELD_2:UNEXPECTED_OK");
        } catch (Throwable t) {
            System.out.println("FIELD_2:" + t.getClass().getName());
        }

        Constructor<BadCtorInit> c = BadCtorInit.class.getDeclaredConstructor();
        try {
            c.newInstance();
            System.out.println("CTOR_1:UNEXPECTED_OK");
        } catch (Throwable t) {
            System.out.println("CTOR_1:" + t.getClass().getName());
        }
        try {
            c.newInstance();
            System.out.println("CTOR_2:UNEXPECTED_OK");
        } catch (Throwable t) {
            System.out.println("CTOR_2:" + t.getClass().getName());
        }
    }
}
