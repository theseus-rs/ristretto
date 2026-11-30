import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("RangeBounds").majorVersion(49);
        // Case 1: athrow AT start_pc -> caught!
        cb.withMethod(9, "atStart", "()I", 2, 0, c -> {
            CodeBuilder.Label s = c.newLabel(), e = c.newLabel(), h = c.newLabel();
            c.newObject("java/lang/RuntimeException").dup()
             .invokespecial("java/lang/RuntimeException", "<init>", "()V")
             .label(s).athrow().label(e)
             .label(h).pop().bipush(1).ireturn()
             .tryCatch(s, e, h, "java/lang/RuntimeException");
        });
        // Case 2: athrow AT end_pc -> NOT caught!
        cb.withMethod(9, "atEnd", "()I", 2, 0, c -> {
            CodeBuilder.Label s = c.newLabel(), e = c.newLabel(), h = c.newLabel();
            c.label(s)
             .newObject("java/lang/RuntimeException").dup()
             .invokespecial("java/lang/RuntimeException", "<init>", "()V")
             .label(e).athrow()
             .label(h).pop().bipush(1).ireturn()
             .tryCatch(s, e, h, "java/lang/RuntimeException");
        });
        Class<?> cls = new MemoryLoader().define("RangeBounds", cb.build());
        if ((Integer) cls.getMethod("atStart").invoke(null) != 1) throw new AssertionError("start_pc inclusive");
        try {
            cls.getMethod("atEnd").invoke(null);
            throw new AssertionError("end_pc must be exclusive");
        } catch (java.lang.reflect.InvocationTargetException ite) {
            if (!(ite.getCause() instanceof RuntimeException)) throw new AssertionError(ite.getCause());
        }
        System.out.println("JVMS.2.10.ATHROW_PC passed");
    }
}
