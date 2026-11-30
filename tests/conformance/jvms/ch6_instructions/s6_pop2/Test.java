import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("Ch6Pop2")
            .withMethod(9, "f1", "()I", 3, 0, c -> c.bipush(15).bipush(1).bipush(2).pop2().ireturn())
            .withMethod(9, "f2", "()I", 3, 0, c -> c.bipush(16).lconst(99L).pop2().ireturn());
        Class<?> cls = new MemoryLoader().define("Ch6Pop2", cb.build());
        if ((Integer) cls.getMethod("f1").invoke(null) != 15 || (Integer) cls.getMethod("f2").invoke(null) != 16) throw new AssertionError();
        System.out.println("JVMS.6.POP2 passed");
    }
}
