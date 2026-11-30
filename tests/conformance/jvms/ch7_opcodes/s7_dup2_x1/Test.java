import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("OpDup2X1").withMethod(9, "run", "()I", 5, 1, c -> c.iconst(4).lconst(10L).u1(0x5D).l2i().iadd().istore(0).l2i().iload(0).iadd().ireturn());
        if ((Integer) new MemoryLoader().define("OpDup2X1", cb.build()).getMethod("run").invoke(null) != 24) throw new AssertionError();
        System.out.println("JVMS.7.DUP2_X1 passed");
    }
}
