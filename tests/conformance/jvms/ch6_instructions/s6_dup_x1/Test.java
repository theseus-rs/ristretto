import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("Ch6DupX1").withMethod(9, "run", "()I", 3, 0, c -> c.iconst(2).iconst(5).dupX1().iadd().iadd().ireturn());
        if ((Integer) new MemoryLoader().define("Ch6DupX1", cb.build()).getMethod("run").invoke(null) != 12) throw new AssertionError();
        System.out.println("JVMS.6.DUP_X1 passed");
    }
}
