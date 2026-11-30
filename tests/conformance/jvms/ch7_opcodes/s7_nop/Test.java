import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("OpNop").withMethod(9, "run", "()I", 1, 0, c -> c.bipush(7).u1(0x00).ireturn());
        if ((Integer) new MemoryLoader().define("OpNop", cb.build()).getMethod("run").invoke(null) != 7) throw new AssertionError();
        System.out.println("JVMS.7.NOP passed");
    }
}
