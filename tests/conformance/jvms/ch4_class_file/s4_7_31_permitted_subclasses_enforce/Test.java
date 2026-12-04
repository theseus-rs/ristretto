import support.*;

public class Test {
    public static sealed class SealedBase permits PermittedSub {}
    public static final class PermittedSub extends SealedBase {}

    public static sealed interface SealedIface permits PermittedImpl {}
    public static final class PermittedImpl implements SealedIface {}

    public static void main(String[] args) throws Throwable {
        Checks.assertTrue(SealedBase.class.isSealed(), "SealedBase isSealed");
        Checks.assertTrue(SealedIface.class.isSealed(), "SealedIface isSealed");

        byte[] rogueSub = ClassBuilder.of("RogueSub")
            .majorVersion(61)
            .superClass("Test$SealedBase")
            .withDefaultConstructor()
            .build();
        MemoryLoader loader = new MemoryLoader();
        Checks.assertThrows(IncompatibleClassChangeError.class,
            () -> loader.define("RogueSub", rogueSub),
            "unpermitted subclass of sealed class must fail with ICCE");

        byte[] rogueImpl = ClassBuilder.of("RogueImpl")
            .majorVersion(61)
            .addInterface("Test$SealedIface")
            .withDefaultConstructor()
            .build();
        Checks.assertThrows(IncompatibleClassChangeError.class,
            () -> loader.define("RogueImpl", rogueImpl),
            "unpermitted implementor of sealed interface must fail with ICCE");

        System.out.println("JVMS.4.7.31.PERMITTED_SUBCLASSES_ENFORCE passed");
    }
}
