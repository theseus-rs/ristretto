import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("Ch6JsrW").majorVersion(49).withMethod(9, "run", "()I", 2, 2, c -> {
            CodeBuilder.Label sub = c.newLabel();
            c.bipush(5).istore(1).jsrW(sub).iload(1).ireturn().label(sub).astore(0).iload(1).bipush(7).iadd().istore(1).ret(0);
        });
        if ((Integer) new MemoryLoader().define("Ch6JsrW", cb.build()).getMethod("run").invoke(null) != 12) throw new AssertionError();
        System.out.println("JVMS.6.JSR_W passed");
    }
}
