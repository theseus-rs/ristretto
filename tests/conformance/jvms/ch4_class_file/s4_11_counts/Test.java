import support.*;
public class Test {
    public static void main(String[] args) {
        // Declared fields, methods, and interfaces are counted independently and exclude inherited members.
        ClassBuilder cb = ClassBuilder.of("MemberCounts")
            .addInterface("java/io/Serializable")
            .addInterface("java/lang/Cloneable")
            .withField(ClassBuilder.ACC_PUBLIC, "f1", "I")
            .withField(ClassBuilder.ACC_PUBLIC, "f2", "I")
            .withMethod(9, "m1", "()V", 0, 0, c -> c.returnVoid());
        Class<?> cls = new MemoryLoader().define("MemberCounts", cb.build());
        if (cls.getDeclaredFields().length != 2 || cls.getDeclaredMethods().length != 1 || cls.getInterfaces().length != 2) {
            throw new AssertionError("declared counts mismatch");
        }
        System.out.println("JVMS.4.11.COUNTS passed");
    }
}
