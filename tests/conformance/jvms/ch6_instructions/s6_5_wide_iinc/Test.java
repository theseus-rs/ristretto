import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("Ch6WideIinc").withMethod(9, "run", "()I", 2, 300,
            c -> c.bipush(7).istore(1).sipush(1000).istore(260).iinc(260, -400).iload(260).iload(1).iadd().ireturn());
        if ((Integer) new MemoryLoader().define("Ch6WideIinc", cb.build()).getMethod("run").invoke(null) != 607) throw new AssertionError();
        System.out.println("JVMS.6.5.WIDE.IINC passed");
    }
}
