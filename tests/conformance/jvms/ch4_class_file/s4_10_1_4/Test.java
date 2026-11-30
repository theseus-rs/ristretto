import support.*;
import java.io.ByteArrayOutputStream;
public class Test {
    public static void main(String[] args) throws Throwable {
        // At join label, branch has int in local 0, but StackMapTable declares String -> VerifyError
        ClassBuilder cb = ClassBuilder.of("BadJoinFrame");
        cb.withMethod(9, "bad", "(I)I", 1, 1, c -> {
            CodeBuilder.Label join = c.newLabel();
            c.iload(0).ifeq(join).iconst(1).ireturn().label(join).iconst(2).ireturn();
            ByteArrayOutputStream smt = new ByteArrayOutputStream();
            ClassBuilder.writeU2(smt, 1);
            smt.write(255); // full_frame
            ClassBuilder.writeU2(smt, 6); // offset_delta = 6 (pc of join)
            ClassBuilder.writeU2(smt, 1); // 1 local
            smt.write(7); ClassBuilder.writeU2(smt, cb.cp().classInfo("java/lang/String"));
            ClassBuilder.writeU2(smt, 0); // 0 stack
            c.withCodeAttribute("StackMapTable", smt.toByteArray());
        });
        try {
            new MemoryLoader().define("BadJoinFrame", cb.build()).getMethod("bad", int.class).invoke(null, 0);
            throw new AssertionError("incompatible join frame accepted");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.10.1.4 passed");
    }
}
