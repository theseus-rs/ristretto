import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("ArgZeroCheck")
            .withDefaultConstructor()
            .withMethod(ClassBuilder.ACC_PUBLIC, "inst", "(I)I", 2, 2,
                c -> c.aload(0).pop().iload(1).ireturn())
            .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "stat", "(I)I", 1, 1,
                c -> c.iload(0).ireturn());
        Class<?> cls = new MemoryLoader().define("ArgZeroCheck", cb.build());
        Object obj = cls.getConstructor().newInstance();
        if ((Integer) cls.getMethod("inst", int.class).invoke(obj, 13) != 13
                || (Integer) cls.getMethod("stat", int.class).invoke(null, 29) != 29) {
            throw new AssertionError("local 0 binding");
        }
        System.out.println("JVMS.2.6.1.ARGUMENT_ZERO passed");
    }
}
