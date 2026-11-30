import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("LostMonitor")
            .withDefaultConstructor()
            .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_SYNCHRONIZED, "run", "()F", 3, 1,
                c -> c.aload(0).monitorexit().fconst(1.0f).u1(174));
        Object obj = new MemoryLoader().define("LostMonitor", cb.build()).getConstructor().newInstance();
        try {
            obj.getClass().getMethod("run").invoke(obj);
            throw new AssertionError("expected IllegalMonitorStateException");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof IllegalMonitorStateException)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.FRETURN.RUNTIME-100 passed");
    }
}
