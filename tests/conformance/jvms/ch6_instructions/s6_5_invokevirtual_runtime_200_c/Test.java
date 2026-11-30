import support.*;
public class Test {
    public interface A { default int m() { return 1; } }
    public interface B { default int m() { return 2; } }
    public static void main(String[] args) throws Throwable {
        byte[] conflictBytes = ClassBuilder.of("VirtConflict")
            .addInterface("Test$A").addInterface("Test$B")
            .withDefaultConstructor().build();
        byte[] callerBytes = ClassBuilder.of("VirtCaller")
            .withMethod(9, "call", "(LVirtConflict;)I", 1, 1,
                c -> c.aload(0).invokevirtual("VirtConflict", "m", "()I").ireturn()).build();
        MemoryLoader loader = new MemoryLoader().put("VirtConflict", conflictBytes).put("VirtCaller", callerBytes);
        Class<?> cCls = loader.loadClass("VirtConflict");
        Object obj = cCls.getConstructor().newInstance();
        try {
            loader.loadClass("VirtCaller").getMethod("call", cCls).invoke(null, obj);
            throw new AssertionError("expected IncompatibleClassChangeError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof IncompatibleClassChangeError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.INVOKEVIRTUAL.RUNTIME-200-C passed");
    }
}
