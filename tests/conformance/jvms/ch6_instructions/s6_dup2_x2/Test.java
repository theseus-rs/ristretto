import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("Ch6Dup2X2")
            .withMethod(9, "f1", "()I", 6, 0, c -> c.iconst(1).iconst(2).iconst(3).iconst(4).dup2X2().iadd().iadd().iadd().iadd().iadd().ireturn()) // 3+4+1+2+3+4=17
            .withMethod(9, "f4", "()I", 6, 0, c -> c.lconst(5L).lconst(8L).dup2X2().ladd().ladd().l2i().ireturn()); // 21
        Class<?> cls = new MemoryLoader().define("Ch6Dup2X2", cb.build());
        if ((Integer) cls.getMethod("f1").invoke(null) != 17 || (Integer) cls.getMethod("f4").invoke(null) != 21) throw new AssertionError();
        System.out.println("JVMS.6.DUP2_X2 passed");
    }
}
