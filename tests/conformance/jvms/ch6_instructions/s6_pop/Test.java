import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("Ch6Pop").withMethod(9, "run", "()I", 2, 0, c -> c.bipush(14).bipush(99).pop().ireturn());
        if ((Integer) new MemoryLoader().define("Ch6Pop", cb.build()).getMethod("run").invoke(null) != 14) throw new AssertionError();
        System.out.println("JVMS.6.POP passed");
    }
}
