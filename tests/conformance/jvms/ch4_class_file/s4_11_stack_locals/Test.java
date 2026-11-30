import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        // Unsigned 16-bit max_locals (> 32767) and two-slot long local near high index
        ClassBuilder cb = ClassBuilder.of("HighLocals")
            .withMethod(9, "run", "()J", 2, 40000, c -> c.lconst(1L).lstore(39998).lload(39998).lreturn());
        if ((Long) new MemoryLoader().define("HighLocals", cb.build()).getMethod("run").invoke(null) != 1L) {
            throw new AssertionError("unsigned u2 max_locals");
        }
        System.out.println("JVMS.4.11.STACK_LOCALS passed");
    }
}
