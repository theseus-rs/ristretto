import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("OpFreturn").withMethod(9, "run", "()F", 1, 0, c -> c.fconst(2.5f).u1(0xAE));
        if ((Float) new MemoryLoader().define("OpFreturn", cb.build()).getMethod("run").invoke(null) != 2.5f) throw new AssertionError();
        System.out.println("JVMS.7.FRETURN passed");
    }
}
