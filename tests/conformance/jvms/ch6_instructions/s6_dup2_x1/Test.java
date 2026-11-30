import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("Ch6Dup2X1")
            .withMethod(9, "f1", "()I", 5, 0, c -> c.iconst(1).iconst(2).iconst(3).dup2X1().iadd().iadd().iadd().iadd().ireturn()) // 2+3+1+2+3=11
            .withMethod(9, "f2", "()I", 5, 1, c -> c.iconst(4).lconst(10L).dup2X1().l2i().iadd().istore(0).l2i().iload(0).iadd().ireturn()); // 24
        Class<?> cls = new MemoryLoader().define("Ch6Dup2X1", cb.build());
        if ((Integer) cls.getMethod("f1").invoke(null) != 11 || (Integer) cls.getMethod("f2").invoke(null) != 24) throw new AssertionError();
        System.out.println("JVMS.6.DUP2_X1 passed");
    }
}
