import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder clean = ClassBuilder.of("DupFormsClean")
            .withMethod(9, "dupX1", "()I", 3, 0, c -> c.iconst(2).iconst(3).dupX1().iadd().iadd().ireturn()) // 3+2+3=8
            .withMethod(9, "dupX2", "()I", 4, 0, c -> c.iconst(1).iconst(2).iconst(3).dupX2().iadd().iadd().iadd().ireturn()) // 3+1+2+3=9
            .withMethod(9, "dup2", "()I", 4, 0, c -> c.lconst(7L).dup2().ladd().l2i().ireturn()) // 14
            .withMethod(9, "dup2X1", "()I", 5, 1, c -> c.iconst(4).lconst(10L).dup2X1().l2i().iadd().istore(0).l2i().iload(0).iadd().ireturn()) // 10+4+10=24
            .withMethod(9, "dup2X2", "()I", 6, 0, c -> c.lconst(5L).lconst(8L).dup2X2().ladd().ladd().l2i().ireturn()); // 8+5+8=21
        Class<?> cls = new MemoryLoader().define("DupFormsClean", clean.build());
        if ((Integer) cls.getMethod("dupX1").invoke(null) != 8
                || (Integer) cls.getMethod("dupX2").invoke(null) != 9
                || (Integer) cls.getMethod("dup2").invoke(null) != 14
                || (Integer) cls.getMethod("dup2X1").invoke(null) != 24
                || (Integer) cls.getMethod("dup2X2").invoke(null) != 21) {
            throw new AssertionError("dup forms mismatch");
        }
        System.out.println("JVMS.2.11.6 passed");
    }
}
