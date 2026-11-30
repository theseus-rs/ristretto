import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("OpDupX2").withMethod(9, "run", "()I", 4, 0, c -> c.iconst(1).iconst(2).iconst(3).u1(0x5B).iadd().iadd().iadd().ireturn());
        if ((Integer) new MemoryLoader().define("OpDupX2", cb.build()).getMethod("run").invoke(null) != 9) throw new AssertionError();
        System.out.println("JVMS.7.DUP_X2 passed");
    }
}
