import java.lang.reflect.InvocationTargetException;
import support.*;

public class Test {
    public static int staticMethod() { return 1; }
    public int instanceMethod() { return 2; }
    public abstract static class AbstractType {}
    public interface InterfaceType {}

    public static void main(String[] args) throws Throwable {
        int flags = ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC;
        byte[] bytes = ClassBuilder.of("MethodKindCaller")
            .withMethod(flags, "staticOnInstance", "()I", 2, 0,
                c -> c.invokestatic("Test", "instanceMethod", "()I").ireturn())
            .withMethod(flags, "virtualOnStatic", "(LTest;)I", 2, 1,
                c -> c.aload(0).invokevirtual("Test", "staticMethod", "()I").ireturn())
            .withMethod(flags, "newAbstract", "()Ljava/lang/Object;", 2, 0,
                c -> c.newObject("Test$AbstractType").pop().aconstNull().areturn())
            .withMethod(flags, "newInterface", "()Ljava/lang/Object;", 2, 0,
                c -> c.newObject("Test$InterfaceType").pop().aconstNull().areturn())
            .build();

        Class<?> caller = new MemoryLoader().define("MethodKindCaller", bytes);
        Test target = new Test();

        try {
            caller.getMethod("staticOnInstance").invoke(null);
            throw new AssertionError("staticOnInstance succeeded");
        } catch (InvocationTargetException e) {
            if (!(e.getCause() instanceof IncompatibleClassChangeError)) {
                throw new AssertionError("staticOnInstance threw " + e.getCause());
            }
        }

        try {
            caller.getMethod("virtualOnStatic", Test.class).invoke(null, target);
            throw new AssertionError("virtualOnStatic succeeded");
        } catch (InvocationTargetException e) {
            if (!(e.getCause() instanceof IncompatibleClassChangeError)) {
                throw new AssertionError("virtualOnStatic threw " + e.getCause());
            }
        }

        for (String name : new String[]{"newAbstract", "newInterface"}) {
            try {
                caller.getMethod(name).invoke(null);
                throw new AssertionError(name + " succeeded");
            } catch (InvocationTargetException e) {
                if (!(e.getCause() instanceof InstantiationError)) {
                    throw new AssertionError(name + " threw " + e.getCause());
                }
            }
        }
        System.out.println("JVMS.5.4.3.BINARY_COMPAT_METHOD_KIND passed");
    }
}
