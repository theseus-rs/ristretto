import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("NewMissing").withMethod(9, "run", "()Ljava/lang/Object;", 2, 0,
            c -> c.newObject("NoSuchNewClass").dup().invokespecial("NoSuchNewClass", "<init>", "()V").areturn()).build();
        try {
            new MemoryLoader().define("NewMissing", bytes).getMethod("run").invoke(null);
            throw new AssertionError("expected NoClassDefFoundError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof NoClassDefFoundError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.NEW.LINKING-100 passed");
    }
}
