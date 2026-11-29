import support.*;
public class Test {
    public static final class FinalSuper {}
    public static void main(String[] args) {
        byte[] bytes = ClassBuilder.of("ExtendsFinal").superClass("Test$FinalSuper").build();
        try {
            new MemoryLoader().define("ExtendsFinal", bytes);
            throw new AssertionError("subclass of final class succeeded");
        } catch (IncompatibleClassChangeError | VerifyError expected) {}
        System.out.println("JVMS.5.3.5.FINAL passed");
    }
}
