import support.*;
public class Test {
    public static void main(String[] args) {
        // REF_invokeVirtual (5) targeting <init> -> ClassFormatError
        ClassBuilder cb1 = ClassBuilder.of("BadMhInit");
        int mr1 = cb1.cp().methodRef("java/lang/Object", "<init>", "()V");
        cb1.cp().methodHandle(ClassBuilder.REF_invokeVirtual, mr1);
        try {
            new MemoryLoader().define("BadMhInit", cb1.build());
            throw new AssertionError("REF_invokeVirtual on <init> accepted");
        } catch (ClassFormatError expected) {}
        // REF_invokeStatic (6) targeting <clinit> -> ClassFormatError
        ClassBuilder cb2 = ClassBuilder.of("BadMhClinit");
        int mr2 = cb2.cp().methodRef("java/lang/Object", "<clinit>", "()V");
        cb2.cp().methodHandle(ClassBuilder.REF_invokeStatic, mr2);
        try {
            new MemoryLoader().define("BadMhClinit", cb2.build());
            throw new AssertionError("REF_invokeStatic on <clinit> accepted");
        } catch (ClassFormatError expected) {}
        System.out.println("JVMS.4.4.8.CONSTRUCTOR passed");
    }
}
