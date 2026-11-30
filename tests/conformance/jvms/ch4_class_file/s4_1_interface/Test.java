import support.*;
public class Test {
    public static void main(String[] args) {
        // Valid interface has ACC_INTERFACE | ACC_ABSTRACT and super_class = java/lang/Object.
        byte[] good = ClassBuilder.of("ValidIface")
            .access(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_INTERFACE | ClassBuilder.ACC_ABSTRACT).build();
        Class<?> cls = new MemoryLoader().define("ValidIface", good);
        if (!cls.isInterface() || cls.getSuperclass() != null) throw new AssertionError("valid interface");
        // Interface without ACC_ABSTRACT must be rejected.
        byte[] bad = ClassBuilder.of("NonAbstractIface")
            .access(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_INTERFACE).build();
        try {
            new MemoryLoader().define("NonAbstractIface", bad);
            throw new AssertionError("interface without ACC_ABSTRACT accepted");
        } catch (ClassFormatError expected) {}
        System.out.println("JVMS.4.1.INTERFACE passed");
    }
}
