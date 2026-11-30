import support.*;
public class Test {
    public static class ConcreteClass { public int ping() { return 1; } }
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("IfaceRefToClass")
            .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "call", "(LTest$ConcreteClass;)I", 1, 1,
                c -> c.aload(0).invokeinterface("Test$ConcreteClass", "ping", "()I", 1).ireturn())
            .build();
        Class<?> cls = new MemoryLoader().define("IfaceRefToClass", bytes);
        try {
            cls.getMethod("call", ConcreteClass.class).invoke(null, new ConcreteClass());
            throw new AssertionError("interface methodref to class succeeded");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof IncompatibleClassChangeError)) throw e.getCause();
        }
        System.out.println("JVMS.5.4.3.4 passed");
    }
}
