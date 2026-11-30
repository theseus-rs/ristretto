import support.*;
public class Test {
    public static void main(String[] args) {
        ClassBuilder cb = ClassBuilder.of("BadBsmIdx");
        int mh = cb.cp().methodHandle(ClassBuilder.REF_invokeStatic,
            cb.cp().methodRef("java/lang/Object", "toString", "()Ljava/lang/String;"));
        cb.addBootstrapMethod(mh); // only index 0 exists
        cb.cp().invokeDynamic(5, "call", "()V"); // out-of-range bsm index 5
        try {
            new MemoryLoader().define("BadBsmIdx", cb.build());
            throw new AssertionError("out-of-range bootstrap_method_attr_index accepted");
        } catch (ClassFormatError expected) {}
        System.out.println("JVMS.4.4.10.BOOTSTRAP_INDEX passed");
    }
}
