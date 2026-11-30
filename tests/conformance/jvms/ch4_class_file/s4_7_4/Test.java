import support.*;
import java.io.ByteArrayOutputStream;
public class Test {
    public static void main(String[] args) throws Throwable {
        // StackMapTable declaring wrong stack item (String) when branch pushes int -> VerifyError
        ClassBuilder cb = ClassBuilder.of("BadStackMap");
        cb.withMethod(9, "bad", "(I)I", 2, 1, c -> {
            CodeBuilder.Label target = c.newLabel();
            c.iload(0).ifeq(target).iconst(1).ireturn().label(target).iconst(2).ireturn();
            // Emit StackMapTable with same_locals_1_stack_item at target claiming String on stack (actually empty)
            ByteArrayOutputStream smt = new ByteArrayOutputStream();
            ClassBuilder.writeU2(smt, 1); // 1 frame
            smt.write(64 + 6); // same_locals_1_stack_item_frame, offset_delta=6 (pc of target)
            smt.write(7); // ITEM_Object
            ClassBuilder.writeU2(smt, cb.cp().classInfo("java/lang/String"));
            c.withCodeAttribute("StackMapTable", smt.toByteArray());
        });
        try {
            Class<?> cls = new MemoryLoader().define("BadStackMap", cb.build());
            cls.getMethod("bad", int.class).invoke(null, 0);
            throw new AssertionError("inconsistent StackMapTable accepted");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.7.4 passed");
    }
}
