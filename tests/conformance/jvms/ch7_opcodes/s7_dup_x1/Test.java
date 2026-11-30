import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("OpDupX1").withMethod(9, "run", "()I", 3, 0, c -> c.iconst(2).iconst(3).u1(0x5A).iadd().iadd().ireturn());
        if ((Integer) new MemoryLoader().define("OpDupX1", cb.build()).getMethod("run").invoke(null) != 8) throw new AssertionError();
        System.out.println("JVMS.7.DUP_X1 passed");
    }
}
