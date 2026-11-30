import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("AthrowUnmatched")
            .withMethod(9, "run", "(Ljava/lang/Object;)V", 3, 1, c -> c
                .aload(0).monitorenter()
                .newObject("java/lang/IllegalStateException").dup()
                .invokespecial("java/lang/IllegalStateException", "<init>", "()V").athrow());
        Class<?> cls = new MemoryLoader().define("AthrowUnmatched", cb.build());
        try {
            cls.getMethod("run", Object.class).invoke(null, new Object());
            throw new AssertionError("expected exception");
        } catch (java.lang.reflect.InvocationTargetException e) {
            Throwable cause = e.getCause();
            if (!(cause instanceof IllegalStateException || cause instanceof IllegalMonitorStateException)) {
                throw cause;
            }
        }
        System.out.println("JVMS.6.5.ATHROW.RUNTIME-120 passed");
    }
}
