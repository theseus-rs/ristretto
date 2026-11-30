import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("TablePad");
        for (int nops = 0; nops < 4; nops++) {
            final int count = nops;
            cb.withMethod(9, "pad" + count, "(I)I", 2, 1, c -> {
                for (int i = 0; i < count; i++) c.nop();
                CodeBuilder.Label l0 = c.newLabel(), l1 = c.newLabel(), def = c.newLabel();
                c.sameFrames(l0, l1, def);
                c.iload(0).tableswitch(0, 1, def, l0, l1)
                 .label(l0).bipush(10).ireturn()
                 .label(l1).bipush(20).ireturn()
                 .label(def).bipush(30).ireturn();
            });
        }
        Class<?> cls = new MemoryLoader().define("TablePad", cb.build());
        for (int i = 0; i < 4; i++) {
            if ((Integer) cls.getMethod("pad" + i, int.class).invoke(null, 0) != 10
                    || (Integer) cls.getMethod("pad" + i, int.class).invoke(null, 1) != 20
                    || (Integer) cls.getMethod("pad" + i, int.class).invoke(null, 9) != 30) {
                throw new AssertionError("padding " + i);
            }
        }
        System.out.println("JVMS.6.5.TABLESWITCH.PADDING passed");
    }
}
