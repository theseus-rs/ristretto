import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("FinalSealed").majorVersion(61).access(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_SUPER | ClassBuilder.ACC_FINAL).withPermittedSubclasses("Sub").build();
        try {
            Class<?> cls = new MemoryLoader().define("FinalSealed", bytes);
            throw new AssertionError("expected ClassFormatError");
        } catch (ClassFormatError expected) {
        }
        System.out.println("JVMS.4.1.ACCESS_FLAGS passed");
    }
}
