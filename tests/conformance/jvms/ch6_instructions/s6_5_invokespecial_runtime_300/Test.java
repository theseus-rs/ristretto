import support.*;
public class Test {
    public interface A { default int m() { return 1; } }
    public interface B { default int m() { return 2; } }
    public static class Mid implements A, B { public int m() { return 3; } }
    public static void main(String[] args) throws Throwable {
        // Superinterface conflict invoked via invokespecial on abstract intermediate class
        byte[] midBytes = ClassBuilder.of("MidNoM").access(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_ABSTRACT)
            .addInterface("Test$A").addInterface("Test$B").withDefaultConstructor().build();
        byte[] subBytes = ClassBuilder.of("SubSpecConflict").superClass("MidNoM")
            .withMethod(ClassBuilder.ACC_PUBLIC, "<init>", "()V", 1, 1,
                c -> c.aload(0).invokespecial("MidNoM", "<init>", "()V").returnVoid())
            .withMethod(ClassBuilder.ACC_PUBLIC, "callSuper", "()I", 1, 1,
                c -> c.aload(0).invokespecial("MidNoM", "m", "()I").ireturn())
            .build();
        MemoryLoader loader = new MemoryLoader();
        loader.put("MidNoM", midBytes).put("SubSpecConflict", subBytes);
        Object sub = loader.loadClass("SubSpecConflict").getConstructor().newInstance();
        try {
            sub.getClass().getMethod("callSuper").invoke(sub);
            throw new AssertionError("expected IncompatibleClassChangeError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof IncompatibleClassChangeError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.INVOKESPECIAL.RUNTIME-300 passed");
    }
}
