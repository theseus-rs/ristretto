import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("OpJsrW").majorVersion(49).withMethod(9, "run", "()I", 2, 2, c -> {
            CodeBuilder.Label sub = c.newLabel();
            c.bipush(6).istore(1).jsrW(sub).iload(1).ireturn().label(sub).astore(0).iload(1).bipush(5).iadd().istore(1).ret(0);
        });
        if ((Integer) new MemoryLoader().define("OpJsrW", cb.build()).getMethod("run").invoke(null) != 11) throw new AssertionError();
        System.out.println("JVMS.7.JSR_W passed");
    }
}
