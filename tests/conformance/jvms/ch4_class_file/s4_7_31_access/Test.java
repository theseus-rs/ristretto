import support.*;
public class Test {
    public static void main(String[] args) {
        // Non-public subclass in different package from sealed parent in unnamed module -> IncompatibleClassChangeError
        byte[] base = ClassBuilder.of("p1/SealedParent").majorVersion(61)
            .withPermittedSubclasses("p2/PkgSub").withDefaultConstructor().build();
        byte[] sub = ClassBuilder.of("p2/PkgSub").majorVersion(61)
            .access(ClassBuilder.ACC_SUPER) // package-private!
            .superClass("p1/SealedParent")
            .withMethod(ClassBuilder.ACC_PUBLIC, "<init>", "()V", 1, 1,
                c -> c.aload(0).invokespecial("p1/SealedParent", "<init>", "()V").returnVoid()).build();
        MemoryLoader loader = new MemoryLoader();
        loader.define("p1.SealedParent", base);
        try {
            loader.define("p2.PkgSub", sub);
            throw new AssertionError("cross-package non-public sealed subclass accepted");
        } catch (IncompatibleClassChangeError expected) {}
        System.out.println("JVMS.4.7.31.ACCESS passed");
    }
}
