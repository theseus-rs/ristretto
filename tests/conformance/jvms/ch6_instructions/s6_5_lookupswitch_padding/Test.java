import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        // Test all 4 opcode PC alignments (0, 1, 2, 3 nops before lookupswitch -> 3, 2, 1, 0 pad bytes).
        ClassBuilder cb = ClassBuilder.of("LookupPad");
        for (int nops = 0; nops < 4; nops++) {
            final int count = nops;
            cb.withMethod(9, "pad" + count, "(I)I", 2, 1, c -> {
                for (int i = 0; i < count; i++) c.nop();
                CodeBuilder.Label l1 = c.newLabel(), l2 = c.newLabel(), def = c.newLabel();
                c.sameFrames(l1, l2, def);
                c.iload(0).lookupswitch(def, new int[]{-10, 50}, new CodeBuilder.Label[]{l1, l2})
                 .label(l1).bipush(11).ireturn()
                 .label(l2).bipush(22).ireturn()
                 .label(def).bipush(33).ireturn();
            });
        }
        Class<?> cls = new MemoryLoader().define("LookupPad", cb.build());
        for (int i = 0; i < 4; i++) {
            if ((Integer) cls.getMethod("pad" + i, int.class).invoke(null, -10) != 11
                    || (Integer) cls.getMethod("pad" + i, int.class).invoke(null, 50) != 22
                    || (Integer) cls.getMethod("pad" + i, int.class).invoke(null, 0) != 33) {
                throw new AssertionError("padding " + i);
            }
        }
        System.out.println("JVMS.6.5.LOOKUPSWITCH.PADDING passed");
    }
}
