import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("BothNest").majorVersion(55).withNestHost("A").withNestMembers("B").build();
        try {
            Class<?> cls = new MemoryLoader().define("BothNest", bytes);
            throw new AssertionError("expected ClassFormatError");
        } catch (ClassFormatError expected) {
        }
        System.out.println("JVMS.4.7.28.EXCLUSIVE passed");
    }
}
