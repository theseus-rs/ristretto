import support.*;
import java.io.ByteArrayOutputStream;
public class Test {
    public static void main(String[] args) throws Throwable {
        // Invalid type transition inside a reachable exception handler (tries to iadd Throwable + int) -> VerifyError
        ClassBuilder cb = ClassBuilder.of("BadHandlerBody");
        cb.withMethod(9, "bad", "()I", 2, 0, c -> {
            CodeBuilder.Label s = c.newLabel(), e = c.newLabel(), h = c.newLabel();
            c.label(s).iconst(1).label(e).ireturn()
             .label(h).iconst(1).iadd().ireturn()
             .tryCatch(s, e, h, "java/lang/RuntimeException");
            ByteArrayOutputStream smt = new ByteArrayOutputStream();
            ClassBuilder.writeU2(smt, 1);
            smt.write(64 + 2); // pc of h = 2
            smt.write(7); ClassBuilder.writeU2(smt, cb.cp().classInfo("java/lang/RuntimeException"));
            c.withCodeAttribute("StackMapTable", smt.toByteArray());
        });
        try {
            new MemoryLoader().define("BadHandlerBody", cb.build()).getMethod("bad").invoke(null);
            throw new AssertionError("bad transition in handler accepted");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.10.1.9 passed");
    }
}
