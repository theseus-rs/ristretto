import support.*;
import java.io.ByteArrayOutputStream;
public class Test {
    public static void main(String[] args) throws Throwable {
        // ITEM_Uninitialized(offset=99) pointing to non-new offset -> VerifyError
        ClassBuilder cb = ClassBuilder.of("BadUninitFrame");
        cb.withMethod(9, "bad", "(I)V", 2, 1, c -> {
            CodeBuilder.Label t = c.newLabel();
            c.iload(0).ifeq(t).returnVoid().label(t).returnVoid();
            ByteArrayOutputStream smt = new ByteArrayOutputStream();
            ClassBuilder.writeU2(smt, 1);
            smt.write(64 + 5); // same_locals_1_stack_item at offset 5
            smt.write(8); // ITEM_Uninitialized
            ClassBuilder.writeU2(smt, 0); // offset 0 is iload_0, NOT new!
            c.withCodeAttribute("StackMapTable", smt.toByteArray());
        });
        try {
            Class<?> cls = new MemoryLoader().define("BadUninitFrame", cb.build());
            cls.getMethod("bad", int.class).invoke(null, 0);
            throw new AssertionError("bad ITEM_Uninitialized offset accepted");
        } catch (VerifyError | ClassFormatError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError || e.getCause() instanceof ClassFormatError)) throw e.getCause();
        }
        System.out.println("JVMS.4.7.4.UNINITIALIZED passed");
    }
}
