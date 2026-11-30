import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("LegacyFinally").majorVersion(49);
        cb.withMethod(9, "run", "()I", 2, 3, c -> {
            CodeBuilder.Label sub = c.newLabel();
            c.bipush(10).istore(1).bipush(30).istore(2)
             .jsr(sub)
             .iload(1).iload(2).iadd().ireturn() // local 2 preserved across jsr/ret!
             .label(sub).astore(0).iload(1).iconst(2).iadd().istore(1).ret(0);
        });
        if ((Integer) new MemoryLoader().define("LegacyFinally", cb.build()).getMethod("run").invoke(null) != 42) {
            throw new AssertionError("legacy subroutine local preservation");
        }
        System.out.println("JVMS.4.10.2.5 passed");
    }
}
