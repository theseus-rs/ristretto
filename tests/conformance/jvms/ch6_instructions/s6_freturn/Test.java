import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("Ch6Freturn").withMethod(9, "run", "()F", 1, 0, c -> c.fconst(3.5f).freturn());
        if ((Float) new MemoryLoader().define("Ch6Freturn", cb.build()).getMethod("run").invoke(null) != 3.5f) throw new AssertionError();
        System.out.println("JVMS.6.FRETURN passed");
    }
}
