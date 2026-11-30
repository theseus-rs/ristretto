import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("OpPop2").withMethod(9, "run", "()I", 3, 0, c -> c.bipush(6).lconst(99L).u1(0x58).ireturn());
        if ((Integer) new MemoryLoader().define("OpPop2", cb.build()).getMethod("run").invoke(null) != 6) throw new AssertionError();
        System.out.println("JVMS.7.POP2 passed");
    }
}
