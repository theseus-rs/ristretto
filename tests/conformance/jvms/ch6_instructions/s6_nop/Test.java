import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("Ch6Nop").withMethod(9, "run", "()I", 1, 0, c -> c.bipush(13).nop().nop().ireturn());
        if ((Integer) new MemoryLoader().define("Ch6Nop", cb.build()).getMethod("run").invoke(null) != 13) throw new AssertionError();
        System.out.println("JVMS.6.NOP passed");
    }
}
