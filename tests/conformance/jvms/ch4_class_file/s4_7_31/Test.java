import support.*;
public class Test {
    public static void main(String[] args) {
        byte[] base = ClassBuilder.of("SealedBase").majorVersion(61)
            .withPermittedSubclasses("AllowedSub").withDefaultConstructor().build();
        byte[] rogue = ClassBuilder.of("RogueSub").majorVersion(61)
            .superClass("SealedBase").withDefaultConstructor().build();
        MemoryLoader loader = new MemoryLoader();
        loader.define("SealedBase", base);
        try {
            loader.define("RogueSub", rogue);
            throw new AssertionError("unpermitted subclass of sealed class defined");
        } catch (IncompatibleClassChangeError expected) {}
        System.out.println("JVMS.4.7.31 passed");
    }
}
