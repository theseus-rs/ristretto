import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("OpLreturn").withMethod(9, "run", "()J", 2, 0, c -> c.lconst(123456789012L).u1(0xAD));
        if ((Long) new MemoryLoader().define("OpLreturn", cb.build()).getMethod("run").invoke(null) != 123456789012L) throw new AssertionError();
        System.out.println("JVMS.7.LRETURN passed");
    }
}
