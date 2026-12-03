import java.lang.reflect.InvocationTargetException;
import support.*;

public class Test {
    public static int staticField = 10;
    public int instanceField = 20;
    public final int finalField = 30;

    public static void main(String[] args) throws Throwable {
        int flags = ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC;
        byte[] bytes = ClassBuilder.of("FieldKindCaller")
            .withMethod(flags, "getStaticAsInstance", "(LTest;)I", 2, 1,
                c -> c.aload(0).getfield("Test", "staticField", "I").ireturn())
            .withMethod(flags, "putStaticAsInstance", "(LTest;)V", 2, 1,
                c -> c.aload(0).iconst(1).putfield("Test", "staticField", "I").returnVoid())
            .withMethod(flags, "getInstanceAsStatic", "()I", 2, 0,
                c -> c.getstatic("Test", "instanceField", "I").ireturn())
            .withMethod(flags, "putInstanceAsStatic", "()V", 2, 0,
                c -> c.iconst(1).putstatic("Test", "instanceField", "I").returnVoid())
            .withMethod(flags, "putExternalFinal", "(LTest;)V", 2, 1,
                c -> c.aload(0).iconst(99).putfield("Test", "finalField", "I").returnVoid())
            .build();

        Class<?> caller = new MemoryLoader().define("FieldKindCaller", bytes);
        Test target = new Test();

        for (String name : new String[]{"getStaticAsInstance", "putStaticAsInstance"}) {
            try {
                caller.getMethod(name, Test.class).invoke(null, target);
                throw new AssertionError(name + " should have thrown IncompatibleClassChangeError");
            } catch (InvocationTargetException e) {
                if (!(e.getCause() instanceof IncompatibleClassChangeError)) {
                    throw new AssertionError(name + " threw " + e.getCause());
                }
            }
        }
        for (String name : new String[]{"getInstanceAsStatic", "putInstanceAsStatic"}) {
            try {
                caller.getMethod(name).invoke(null);
                throw new AssertionError(name + " should have thrown IncompatibleClassChangeError");
            } catch (InvocationTargetException e) {
                if (!(e.getCause() instanceof IncompatibleClassChangeError)) {
                    throw new AssertionError(name + " threw " + e.getCause());
                }
            }
        }
        try {
            caller.getMethod("putExternalFinal", Test.class).invoke(null, target);
            throw new AssertionError("putExternalFinal should have thrown IllegalAccessError");
        } catch (InvocationTargetException e) {
            if (!(e.getCause() instanceof IllegalAccessError)) {
                throw new AssertionError("putExternalFinal threw " + e.getCause());
            }
        }
        System.out.println("JVMS.5.4.3.BINARY_COMPAT_FIELD_KIND passed");
    }
}
