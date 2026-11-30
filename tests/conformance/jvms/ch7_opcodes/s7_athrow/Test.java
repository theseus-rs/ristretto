import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpAthrow")
            .withMethod(9, "run", "()V", 2, 0, c -> c.newObject("java/lang/IllegalStateException").dup()
                .invokespecial("java/lang/IllegalStateException", "<init>", "()V").u1(0xBF));
        Class<?> cls = new MemoryLoader().define("OpAthrow", cb.build());
        try {
            cls.getMethod("run").invoke(null);
            throw new AssertionError("JVMS.7.ATHROW did not throw");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof IllegalStateException)) throw e.getCause();
        }
        System.out.println("JVMS.7.ATHROW passed");
    }
}
