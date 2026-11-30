import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("OpDup2X2").withMethod(9, "run", "()I", 6, 0, c -> c.lconst(5L).lconst(8L).u1(0x5E).ladd().ladd().l2i().ireturn());
        if ((Integer) new MemoryLoader().define("OpDup2X2", cb.build()).getMethod("run").invoke(null) != 21) throw new AssertionError();
        System.out.println("JVMS.7.DUP2_X2 passed");
    }
}
