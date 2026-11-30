import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("UnmatchedMonitor")
            .withMethod(9, "run", "(Ljava/lang/Object;)V", 3, 1,
                c -> c.aload(0).monitorenter().u1(177));
        Class<?> cls = new MemoryLoader().define("UnmatchedMonitor", cb.build());
        Object lock = new Object();
        String outcome;
        try {
            cls.getMethod("run", Object.class).invoke(null, lock);
            outcome = "returned";
        } catch (java.lang.reflect.InvocationTargetException e) {
            outcome = e.getCause().getClass().getSimpleName();
        }
        if (!"returned".equals(outcome) && !"IllegalMonitorStateException".equals(outcome)) {
            throw new AssertionError("unexpected: " + outcome);
        }
        System.out.println("JVMS.6.5.RETURN.RUNTIME-110 passed");
    }
}
