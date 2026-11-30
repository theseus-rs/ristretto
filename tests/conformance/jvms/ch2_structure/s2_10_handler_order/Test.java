import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("HandlerOrder").majorVersion(49);
        cb.withMethod(9, "run", "()I", 2, 0, c -> {
            CodeBuilder.Label s = c.newLabel(), e = c.newLabel(), h1 = c.newLabel(), h2 = c.newLabel();
            c.label(s)
             .newObject("java/lang/IllegalArgumentException").dup()
             .invokespecial("java/lang/IllegalArgumentException", "<init>", "()V").athrow()
             .label(e)
             .label(h1).pop().bipush(11).ireturn()
             .label(h2).pop().bipush(22).ireturn()
             .tryCatch(s, e, h1, "java/lang/RuntimeException")
             .tryCatch(s, e, h2, "java/lang/IllegalArgumentException");
        });
        Class<?> cls = new MemoryLoader().define("HandlerOrder", cb.build());
        if ((Integer) cls.getMethod("run").invoke(null) != 11) {
            throw new AssertionError("earlier matching handler must win");
        }
        System.out.println("JVMS.2.10.HANDLER_ORDER passed");
    }
}
