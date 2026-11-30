import support.*;
public class Test {
    public static class Host { public static void s() {} }
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("SpecStatic").superClass("Test$Host")
            .withMethod(ClassBuilder.ACC_PUBLIC, "<init>", "()V", 1, 1,
                c -> c.aload(0).invokespecial("Test$Host", "<init>", "()V").returnVoid())
            .withMethod(ClassBuilder.ACC_PUBLIC, "run", "()V", 1, 1,
                c -> c.aload(0).invokespecial("Test$Host", "s", "()V").returnVoid()).build();
        Object obj = new MemoryLoader().define("SpecStatic", bytes).getConstructor().newInstance();
        try {
            obj.getClass().getMethod("run").invoke(obj);
            throw new AssertionError("expected IncompatibleClassChangeError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof IncompatibleClassChangeError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.INVOKESPECIAL.LINKING-120 passed");
    }
}
