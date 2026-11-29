import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpTableswitch");
        cb.withMethod(9, "run", "()I", 2, 0, c -> {
            CodeBuilder.Label l0 = c.newLabel(), l1 = c.newLabel(), def = c.newLabel();
            c.sameFrames(l0, l1, def);
            c.iconst(1).tableswitch(0, 1, def, l0, l1)
             .label(l0).iconst(10).ireturn()
             .label(l1).iconst(20).ireturn()
             .label(def).iconst(-1).ireturn();
        });
        Class<?> cls = new MemoryLoader().define("OpTableswitch", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 20) throw new AssertionError("JVMS.6.TABLESWITCH expected 20, got " + res);
        System.out.println("JVMS.6.TABLESWITCH passed");
    }
}
