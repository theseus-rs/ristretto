import support.*;
public class Test {
    public static void main(String[] args) {
        // Methodref using NameAndType with field descriptor "I" -> ClassFormatError
        ClassBuilder cb = ClassBuilder.of("BadMethodRefNt");
        int cIdx = cb.cp().classInfo("java/lang/Object");
        int ntIdx = cb.cp().nameAndType("hashCode", "I");
        cb.cp().addRaw(new byte[]{ClassBuilder.TAG_METHODREF, (byte)(cIdx>>>8), (byte)cIdx, (byte)(ntIdx>>>8), (byte)ntIdx}, false);
        try {
            new MemoryLoader().define("BadMethodRefNt", cb.build());
            throw new AssertionError("Methodref with field descriptor accepted");
        } catch (ClassFormatError expected) {}
        System.out.println("JVMS.4.4.6 passed");
    }
}
