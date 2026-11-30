import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        // Legacy v49 loop iterates type state to fixpoint without StackMapTable.
        ClassBuilder cb = ClassBuilder.of("LegacyLoop").majorVersion(49);
        cb.withMethod(9, "sum", "(I)I", 2, 2, c -> {
            CodeBuilder.Label loop = c.newLabel(), end = c.newLabel();
            c.iconst(0).istore(1)
             .label(loop).iload(0).ifle(end)
             .iload(1).iload(0).iadd().istore(1)
             .iinc(0, -1).gotoLabel(loop)
             .label(end).iload(1).ireturn();
        });
        if ((Integer) new MemoryLoader().define("LegacyLoop", cb.build()).getMethod("sum", int.class).invoke(null, 5) != 15) {
            throw new AssertionError("legacy fixpoint loop");
        }
        System.out.println("JVMS.4.10.2.1 passed");
    }
}
