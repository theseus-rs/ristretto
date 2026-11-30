import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("ExtraMonitorExit").withMethod(9, "run", "(Ljava/lang/Object;)V", 1, 1,
            c -> c.aload(0).monitorenter().aload(0).monitorexit().aload(0).monitorexit().returnVoid()).build();
        Class<?> cls = new MemoryLoader().define("ExtraMonitorExit", bytes);
        try {
            cls.getMethod("run", Object.class).invoke(null, new Object());
            throw new AssertionError("expected IllegalMonitorStateException");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof IllegalMonitorStateException)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.MONITOREXIT.RUNTIME-120 passed");
    }
}
