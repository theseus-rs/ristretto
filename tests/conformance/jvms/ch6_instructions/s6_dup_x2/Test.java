import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("Ch6DupX2")
            .withMethod(9, "f1", "()I", 4, 0, c -> c.iconst(1).iconst(2).iconst(3).dupX2().iadd().iadd().iadd().ireturn())
            .withMethod(9, "f2", "()I", 5, 1, c -> c.lconst(10L).iconst(3).dupX2().istore(0).l2i().iadd().iload(0).iadd().ireturn());
        Class<?> cls = new MemoryLoader().define("Ch6DupX2", cb.build());
        if ((Integer) cls.getMethod("f1").invoke(null) != 9 || (Integer) cls.getMethod("f2").invoke(null) != 16) throw new AssertionError();
        System.out.println("JVMS.6.DUP_X2 passed");
    }
}
