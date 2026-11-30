import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("OpPop").withMethod(9, "run", "()I", 2, 0, c -> c.bipush(5).bipush(99).u1(0x57).ireturn());
        if ((Integer) new MemoryLoader().define("OpPop", cb.build()).getMethod("run").invoke(null) != 5) throw new AssertionError();
        System.out.println("JVMS.7.POP passed");
    }
}
