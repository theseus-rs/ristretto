import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("Ch6Wide").withMethod(9, "run", "()I", 1, 300,
            c -> c.bipush(12).istore(280).iinc(280, 300).iload(280).ireturn());
        if ((Integer) new MemoryLoader().define("Ch6Wide", cb.build()).getMethod("run").invoke(null) != 312) throw new AssertionError();
        System.out.println("JVMS.6.WIDE passed");
    }
}
