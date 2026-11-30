import support.*;
import java.io.ByteArrayOutputStream;
public class Test {
    public static void main(String[] args) throws Throwable {
        // Handler catches Throwable but its StackMapTable claims IllegalStateException (narrower) -> VerifyError
        ClassBuilder cb = ClassBuilder.of("BadHandlerFrame");
        cb.withMethod(9, "bad", "()V", 2, 0, c -> {
            CodeBuilder.Label s = c.newLabel(), e = c.newLabel(), h = c.newLabel();
            c.label(s).nop().label(e).returnVoid().label(h).pop().returnVoid()
             .tryCatch(s, e, h, "java/lang/Throwable");
            ByteArrayOutputStream smt = new ByteArrayOutputStream();
            ClassBuilder.writeU2(smt, 1);
            smt.write(64 + 2); // offset_delta = 2 (pc of h: nop(1)+return(1)=2)
            smt.write(7); ClassBuilder.writeU2(smt, cb.cp().classInfo("java/lang/IllegalStateException"));
            c.withCodeAttribute("StackMapTable", smt.toByteArray());
        });
        try {
            new MemoryLoader().define("BadHandlerFrame", cb.build()).getMethod("bad").invoke(null);
            throw new AssertionError("narrower exception handler frame accepted");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.10.1.6 passed");
    }
}
