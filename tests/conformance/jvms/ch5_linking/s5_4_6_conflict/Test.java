import support.*;
public class Test {
    public interface Left { default int pick() { return 1; } }
    public interface Right { default int pick() { return 2; } }
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("ConflictingImpl")
            .addInterface("Test$Left").addInterface("Test$Right")
            .withDefaultConstructor()
            .build();
        Object inst = new MemoryLoader().define("ConflictingImpl", bytes).getConstructor().newInstance();
        try {
            ((Left) inst).pick();
            throw new AssertionError("conflicting defaults succeeded");
        } catch (IncompatibleClassChangeError expected) {}
        System.out.println("JVMS.5.4.6.CONFLICT passed");
    }
}
