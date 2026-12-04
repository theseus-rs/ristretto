import support.*;

public class Test {
    public interface WithDefault {
        default String greet() {
            return "default";
        }
    }

    public abstract static class AbstractHider implements WithDefault {
        @Override
        public abstract String greet();
    }

    public static void main(String[] args) throws Throwable {
        // Dynamically generate a concrete subclass of AbstractHider that does NOT implement greet().
        byte[] subBytes = ClassBuilder.of("BrokenSub")
            .superClass("Test$AbstractHider")
            .withMethod(ClassBuilder.ACC_PUBLIC, "<init>", "()V", 1, 1,
                c -> c.aload(0).invokespecial("Test$AbstractHider", "<init>", "()V").returnVoid())
            .build();
        Class<?> subClass = new MemoryLoader().define("BrokenSub", subBytes);
        WithDefault instance = (WithDefault) subClass.getDeclaredConstructor().newInstance();

        try {
            instance.greet();
            throw new AssertionError("expected AbstractMethodError via interface");
        } catch (AbstractMethodError expected) {
            // Expected per JVMS 5.4.6.
        }

        AbstractHider asAbstract = (AbstractHider) instance;
        try {
            asAbstract.greet();
            throw new AssertionError("expected AbstractMethodError via abstract superclass");
        } catch (AbstractMethodError expected) {
            // Expected per JVMS 5.4.6.
        }
        System.out.println("JVMS.5.4.6.ABSTRACT_CLASS_SUPERSEDES_DEFAULT passed");
    }
}
