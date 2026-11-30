import support.*;
public class Test {
    public static void main(String[] args) {
        // REF_getField (1) targeting a CONSTANT_Methodref (10) instead of Fieldref (9) -> ClassFormatError
        ClassBuilder cb = ClassBuilder.of("BadMethodHandle");
        int mr = cb.cp().methodRef("java/lang/Object", "toString", "()Ljava/lang/String;");
        cb.cp().methodHandle(ClassBuilder.REF_getField, mr);
        try {
            new MemoryLoader().define("BadMethodHandle", cb.build());
            throw new AssertionError("incompatible MethodHandle kind/target accepted");
        } catch (ClassFormatError expected) {}
        System.out.println("JVMS.4.4.8 passed");
    }
}
