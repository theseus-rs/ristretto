import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        byte[] fooBytes = ClassBuilder.of("ConstraintFoo").withDefaultConstructor().build();
        byte[] providerBytes = ClassBuilder.of("ConstraintProvider")
            .withDefaultConstructor()
            .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "get", "()LConstraintFoo;", 2, 0,
                c -> c.newObject("ConstraintFoo").dup().invokespecial("ConstraintFoo", "<init>", "()V").areturn())
            .build();
        byte[] callerBytes = ClassBuilder.of("ConstraintCaller")
            .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "call", "()Ljava/lang/Object;", 1, 0,
                c -> c.invokestatic("ConstraintProvider", "get", "()LConstraintFoo;").areturn())
            .build();

        MemoryLoader l1 = new MemoryLoader(Test.class.getClassLoader(), true);
        l1.put("ConstraintFoo", fooBytes);
        l1.put("ConstraintProvider", providerBytes);
        Class<?> prov = l1.loadClass("ConstraintProvider");
        if (prov.getMethod("get").invoke(null) == null) throw new AssertionError("initial provider call failed");

        MemoryLoader l2 = new MemoryLoader(l1, true);
        l2.put("ConstraintFoo", fooBytes); // distinct Foo in l2!
        l2.put("ConstraintCaller", callerBytes);
        Class<?> caller = l2.loadClass("ConstraintCaller");
        // Force l2 to load its own ConstraintFoo first, then invoke ConstraintProvider.get() from l2
        l2.loadClass("ConstraintFoo");
        try {
            caller.getMethod("call").invoke(null);
            throw new AssertionError("loader constraint violation succeeded");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof LinkageError)) throw new AssertionError("expected LinkageError", e.getCause());
        }
        // Earlier compatible loader remains usable.
        if (prov.getMethod("get").invoke(null) == null) throw new AssertionError("provider broken");
        System.out.println("JVMS.5.3.4 passed");
    }
}
