import support.*;
public class Test {
    public static void main(String[] args) {
        // CONSTANT_Fieldref pointing to a method descriptor NameAndType
        ClassBuilder cb = ClassBuilder.of("BadFieldRef");
        int clsIdx = cb.cp().classInfo("java/lang/Object");
        int badNt = cb.cp().nameAndType("x", "()V");
        int frIdx = cb.cp().addRaw(new byte[]{ClassBuilder.TAG_FIELDREF, (byte)(clsIdx>>>8), (byte)clsIdx, (byte)(badNt>>>8), (byte)badNt}, false);
        cb.withMethod(9, "m", "()I", 1, 0, c -> c.u1(0xB2).u2(frIdx).ireturn());
        try {
            Class<?> cls = new MemoryLoader().define("BadFieldRef", cb.build());
            cls.getMethod("m").invoke(null);
            throw new AssertionError("Fieldref with method descriptor accepted");
        } catch (ClassFormatError | VerifyError expected) {
        } catch (Exception e) {
            if (!(e.getCause() instanceof ClassFormatError || e.getCause() instanceof VerifyError)) throw new AssertionError(e);
        }
        System.out.println("JVMS.4.4.2 passed");
    }
}
