import java.lang.reflect.InvocationTargetException;
import support.*;

public class Test {
    public static void main(String[] args) throws Throwable {
        // Class references MissingDependency only when trigger == true.
        byte[] bytes = ClassBuilder.of("LazyHolder")
            .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "run", "(Z)I", 2, 1, c -> {
                CodeBuilder.Label skip = c.newLabel();
                c.iload(0).ifeq(skip)
                 .newObject("NonExistentMissingClass").pop()
                 .label(skip)
                 .sameFrames(skip)
                 .bipush(77).ireturn();
            })
            .build();

        Class<?> cls = new MemoryLoader().define("LazyHolder", bytes);
        int res = (Integer) cls.getMethod("run", boolean.class).invoke(null, false);
        Checks.assertEquals(res, 77, "untaken branch referencing missing class must succeed");

        try {
            cls.getMethod("run", boolean.class).invoke(null, true);
            throw new AssertionError("expected NoClassDefFoundError when executing missing-class branch");
        } catch (InvocationTargetException e) {
            if (!(e.getCause() instanceof NoClassDefFoundError)) {
                throw new AssertionError("expected NoClassDefFoundError, got " + e.getCause());
            }
        }
        System.out.println("JLS.12.3.LAZY_RESOLUTION passed");
    }
}
