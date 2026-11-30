import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("Ch6Lreturn").withMethod(9, "run", "()J", 2, 0, c -> c.lconst(0x123456789AL).lreturn());
        if ((Long) new MemoryLoader().define("Ch6Lreturn", cb.build()).getMethod("run").invoke(null) != 0x123456789AL) throw new AssertionError();
        System.out.println("JVMS.6.LRETURN passed");
    }
}
