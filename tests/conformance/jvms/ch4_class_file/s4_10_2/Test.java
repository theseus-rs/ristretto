import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        // Version 49.0 class with branch and NO StackMapTable verifies via type inference!
        ClassBuilder cb = ClassBuilder.of("LegacyInfer").majorVersion(49);
        cb.withMethod(9, "choose", "(I)I", 1, 1, c -> {
            CodeBuilder.Label t = c.newLabel();
            c.iload(0).ifeq(t).bipush(10).ireturn().label(t).bipush(20).ireturn();
        });
        Class<?> cls = new MemoryLoader().define("LegacyInfer", cb.build());
        if ((Integer) cls.getMethod("choose", int.class).invoke(null, 1) != 10
                || (Integer) cls.getMethod("choose", int.class).invoke(null, 0) != 20) {
            throw new AssertionError("legacy v49 inference");
        }
        System.out.println("JVMS.4.10.2 passed");
    }
}
