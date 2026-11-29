import support.*;
public class Test {
    public static class FieldHost { public static int present = 5; public int inst = 9; }
    public static void main(String[] args) throws Throwable {
        int flags = ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC;
        byte[] bytes = ClassBuilder.of("AbsentFieldCaller")
            .withMethod(flags, "missingStatic", "()I", 1, 0,
                c -> c.getstatic("Test$FieldHost", "noSuchStatic", "I").ireturn())
            .withMethod(flags, "wrongDescriptor", "()J", 2, 0,
                c -> c.getstatic("Test$FieldHost", "present", "J").lreturn())
            .withMethod(flags, "missingInstance", "(LTest$FieldHost;)I", 1, 1,
                c -> c.aload(0).getfield("Test$FieldHost", "noSuchInst", "I").ireturn())
            .build();
        Class<?> cls = new MemoryLoader().define("AbsentFieldCaller", bytes);
        for (String m : new String[]{"missingStatic", "wrongDescriptor"}) {
            try {
                cls.getMethod(m).invoke(null);
                throw new AssertionError(m + " succeeded");
            } catch (java.lang.reflect.InvocationTargetException e) {
                if (!(e.getCause() instanceof NoSuchFieldError)) throw e.getCause();
            }
        }
        try {
            cls.getMethod("missingInstance", FieldHost.class).invoke(null, new FieldHost());
            throw new AssertionError("missingInstance succeeded");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof NoSuchFieldError)) throw e.getCause();
        }
        System.out.println("JVMS.5.4.3.2.ABSENT passed");
    }
}
