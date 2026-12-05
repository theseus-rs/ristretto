import support.Checks;
import support.ClassBuilder;
import support.CodeBuilder;
import support.MemoryLoader;

public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("Ch6Wide").majorVersion(49)
            .withMethod(9, "run", "()I", 1, 300,
                c -> c.bipush(12).istore(280).iinc(280, 300).iload(280).ireturn())
            .withMethod(9, "difference", "(FF)F", 2, 257,
                c -> c.fload(1).fstore(256).fload(0).fload(256).fsub().freturn())
            .withMethod(9, "difference", "(DD)D", 4, 258,
                c -> c.dload(2).dstore(256).dload(0).dload(256).dsub().dreturn())
            .withMethod(9, "difference", "(JJ)J", 4, 258,
                c -> c.lload(2).lstore(256).lload(0).lload(256).lsub().lreturn())
            .withMethod(9, "same", "(Ljava/lang/Object;Ljava/lang/Object;)Z", 2, 257, c -> {
                CodeBuilder.Label equal = c.newLabel();
                c.aload(1).astore(256).aload(0).aload(256).ifAcmpeq(equal)
                    .iconst(0).ireturn().label(equal).iconst(1).ireturn();
            });
        Class<?> cls = new MemoryLoader().define("Ch6Wide", cb.build());
        Checks.assertEquals(312, cls.getMethod("run").invoke(null), "wide iinc");
        Checks.assertEquals(5.75f, cls.getMethod("difference", float.class, float.class)
                .invoke(null, 9.25f, 3.5f), "wide float locals");
        Checks.assertEquals(-7.25d, cls.getMethod("difference", double.class, double.class)
                .invoke(null, -3.5d, 3.75d), "wide double locals");
        Checks.assertEquals(0x1_0000_0001L, cls.getMethod("difference", long.class, long.class)
                .invoke(null, 0x2_0000_0003L, 0x1_0000_0002L), "wide long locals");
        java.lang.reflect.Method same = cls.getMethod("same", Object.class, Object.class);
        Object obj = new Object();
        Checks.assertEquals(Boolean.TRUE, same.invoke(null, obj, obj), "reference identity");
        Checks.assertEquals(Boolean.FALSE, same.invoke(null, obj, null), "wide reference slot is distinct");
        System.out.println("JVMS.6.WIDE passed");
    }
}
