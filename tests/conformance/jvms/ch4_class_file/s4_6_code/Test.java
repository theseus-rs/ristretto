import support.*;
public class Test {
    public static void main(String[] args) {
        // Abstract method with Code attribute -> ClassFormatError
        byte[] absWithCode = ClassBuilder.of("AbsWithCode")
            .access(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_ABSTRACT)
            .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_ABSTRACT, "m", "()V", 0, 1, c -> c.returnVoid()).build();
        try {
            new MemoryLoader().define("AbsWithCode", absWithCode);
            throw new AssertionError("abstract method with Code accepted");
        } catch (ClassFormatError expected) {}
        // Concrete non-native method without Code attribute -> ClassFormatError
        byte[] concreteNoCode = ClassBuilder.of("NoCodeMethod")
            .withAbstractMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "m", "()V").build();
        try {
            new MemoryLoader().define("NoCodeMethod", concreteNoCode);
            throw new AssertionError("concrete method without Code accepted");
        } catch (ClassFormatError expected) {}
        System.out.println("JVMS.4.6.CODE passed");
    }
}
