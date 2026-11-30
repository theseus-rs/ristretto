import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("Ch6WideRet").majorVersion(49).withMethod(9, "run", "()I", 2, 300, c -> {
            CodeBuilder.Label sub = c.newLabel();
            c.bipush(11).istore(1).jsr(sub).iload(1).ireturn()
             .label(sub).astore(270).iload(1).bipush(8).iadd().istore(1).ret(270);
        });
        if ((Integer) new MemoryLoader().define("Ch6WideRet", cb.build()).getMethod("run").invoke(null) != 19) throw new AssertionError();
        System.out.println("JVMS.6.5.WIDE.RET passed");
    }
}
