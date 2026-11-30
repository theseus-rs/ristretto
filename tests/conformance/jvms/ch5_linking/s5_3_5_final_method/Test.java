import support.*;
public class Test {
    public static class BaseWithFinal { public final void locked() {} }
    public static void main(String[] args) {
        byte[] bytes = ClassBuilder.of("OverridesFinalMethod")
            .superClass("Test$BaseWithFinal")
            .withMethod(ClassBuilder.ACC_PUBLIC, "locked", "()V", 1, 1, c -> c.returnVoid())
            .build();
        MemoryLoader loader = new MemoryLoader();
        try {
            Class<?> cls = loader.define("OverridesFinalMethod", bytes);
            cls.getDeclaredMethods();
            throw new AssertionError("final method override succeeded");
        } catch (IncompatibleClassChangeError | VerifyError expected) {}
        System.out.println("JVMS.5.3.5.FINAL_METHOD passed");
    }
}
