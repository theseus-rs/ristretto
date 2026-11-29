import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLookupswitch");
        cb.withMethod(9, "run", "()I", 2, 0, c -> {
            CodeBuilder.Label l1 = c.newLabel(), l2 = c.newLabel(), def = c.newLabel();
            c.sameFrames(l1, l2, def);
            c.sipush(500).lookupswitch(def, new int[]{10, 500}, new CodeBuilder.Label[]{l1, l2})
             .label(l1).iconst(1).ireturn()
             .label(l2).iconst(2).ireturn()
             .label(def).iconst(0).ireturn();
        });
        Class<?> cls = new MemoryLoader().define("OpLookupswitch", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 2) throw new AssertionError("JVMS.6.LOOKUPSWITCH expected 2, got " + res);
        System.out.println("JVMS.6.LOOKUPSWITCH passed");
    }
}
