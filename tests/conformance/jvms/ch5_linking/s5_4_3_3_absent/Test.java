import support.*;
public class Test {
    public static class MethodHost { public static int present() { return 11; } }
    public static void main(String[] args) throws Throwable {
        int flags = ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC;
        byte[] bytes = ClassBuilder.of("AbsentMethodCaller")
            .withMethod(flags, "missingStatic", "()V", 1, 0,
                c -> c.invokestatic("Test$MethodHost", "noSuchMethod", "()V").returnVoid())
            .withMethod(flags, "wrongDescriptor", "()J", 2, 0,
                c -> c.invokestatic("Test$MethodHost", "present", "()J").lreturn())
            .withMethod(flags, "missingVirtual", "(LTest$MethodHost;)V", 1, 1,
                c -> c.aload(0).invokevirtual("Test$MethodHost", "absentVirtual", "()V").returnVoid())
            .build();
        Class<?> cls = new MemoryLoader().define("AbsentMethodCaller", bytes);
        for (String m : new String[]{"missingStatic", "wrongDescriptor"}) {
            try {
                cls.getMethod(m).invoke(null);
                throw new AssertionError(m + " succeeded");
            } catch (java.lang.reflect.InvocationTargetException e) {
                if (!(e.getCause() instanceof NoSuchMethodError)) throw e.getCause();
            }
        }
        try {
            cls.getMethod("missingVirtual", MethodHost.class).invoke(null, new MethodHost());
            throw new AssertionError("missingVirtual succeeded");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof NoSuchMethodError)) throw e.getCause();
        }
        System.out.println("JVMS.5.4.3.3.ABSENT passed");
    }
}
