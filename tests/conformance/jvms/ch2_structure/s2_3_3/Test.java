import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("LegacyJsrRet").majorVersion(49);
        cb.withMethod(9, "run", "()I", 2, 2, c -> {
            CodeBuilder.Label sub = c.newLabel();
            c.bipush(10).istore(1)
             .jsr(sub)
             .iload(1).bipush(5).iadd().ireturn()
             .label(sub)
             .astore(0)
             .iload(1).bipush(7).iadd().istore(1)
             .ret(0);
        });
        Class<?> cls = new MemoryLoader().define("LegacyJsrRet", cb.build());
        if ((Integer) cls.getMethod("run").invoke(null) != 22) throw new AssertionError("jsr/ret");
        System.out.println("JVMS.2.3.3 passed");
    }
}
