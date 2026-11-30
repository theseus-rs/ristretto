import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("FinalVolatileField").withField(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_FINAL | ClassBuilder.ACC_VOLATILE, "x", "I").build();
        try {
            Class<?> cls = new MemoryLoader().define("FinalVolatileField", bytes);
            throw new AssertionError("expected ClassFormatError");
        } catch (ClassFormatError expected) {
        }
        System.out.println("JVMS.4.5.FLAGS passed");
    }
}
