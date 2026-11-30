import support.*;
import java.io.ByteArrayOutputStream;
public class Test {
    public static void main(String[] args) throws Exception {
        // Protected block has ints on operand stack, but handler starts with ONLY the caught exception on stack.
        ClassBuilder cb = ClassBuilder.of("HandlerStackReset");
        cb.withMethod(9, "run", "()I", 4, 0, c -> {
            CodeBuilder.Label s = c.newLabel(), e = c.newLabel(), h = c.newLabel();
            c.label(s).iconst(1).iconst(2).newObject("java/lang/RuntimeException").dup()
             .invokespecial("java/lang/RuntimeException", "<init>", "()V").athrow().label(e)
             .label(h).pop().bipush(33).ireturn()
             .tryCatch(s, e, h, "java/lang/RuntimeException");
            ByteArrayOutputStream smt = new ByteArrayOutputStream();
            ClassBuilder.writeU2(smt, 1);
            smt.write(255); // full_frame at h (pc = 10: iconst_1(1)+iconst_2(1)+new(3)+dup(1)+invokespecial(3)+athrow(1)=10)
            ClassBuilder.writeU2(smt, 10);
            ClassBuilder.writeU2(smt, 0); // locals
            ClassBuilder.writeU2(smt, 1); // 1 stack item: RuntimeException
            smt.write(7); ClassBuilder.writeU2(smt, cb.cp().classInfo("java/lang/RuntimeException"));
            c.withCodeAttribute("StackMapTable", smt.toByteArray());
        });
        if ((Integer) new MemoryLoader().define("HandlerStackReset", cb.build()).getMethod("run").invoke(null) != 33) {
            throw new AssertionError();
        }
        System.out.println("JVMS.4.10.1.4.HANDLER passed");
    }
}
