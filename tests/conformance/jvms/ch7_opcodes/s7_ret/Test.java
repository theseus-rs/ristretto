import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("OpRet").majorVersion(49).withMethod(9, "run", "()I", 2, 2, c -> {
            CodeBuilder.Label sub = c.newLabel();
            c.bipush(3).istore(1).jsr(sub).iload(1).bipush(2).imul().ireturn().label(sub).astore(0).iload(1).bipush(4).iadd().istore(1).ret(0);
        });
        if ((Integer) new MemoryLoader().define("OpRet", cb.build()).getMethod("run").invoke(null) != 14) throw new AssertionError();
        System.out.println("JVMS.7.RET passed");
    }
}
