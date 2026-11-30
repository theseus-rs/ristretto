import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("OpMultianewarray").withMethod(9, "run", "()I", 3, 0,
            c -> c.iconst(2).iconst(3).multianewarray("[[I", 2).arraylength().ireturn());
        if ((Integer) new MemoryLoader().define("OpMultianewarray", cb.build()).getMethod("run").invoke(null) != 2) throw new AssertionError();
        System.out.println("JVMS.7.MULTIANEWARRAY passed");
    }
}
