import support.*;
public class Test {
    public interface I { void ping(); }
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("IfaceWrongRecv").withMethod(9, "run", "(Ljava/lang/Object;)V", 1, 1,
            c -> c.aload(0).invokeinterface("Test$I", "ping", "()V", 1).returnVoid()).build();
        try {
            new MemoryLoader().define("IfaceWrongRecv", bytes).getMethod("run", Object.class).invoke(null, "not-I");
            throw new AssertionError("expected IncompatibleClassChangeError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof IncompatibleClassChangeError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.INVOKEINTERFACE.RUNTIME-110 passed");
    }
}
