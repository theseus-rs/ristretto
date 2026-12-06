import support.ClassBuilder;
import support.CodeBuilder;
import support.MemoryLoader;

public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("HasMissingParam")
                .withDefaultConstructor()
                .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "useMissing",
                        "(LMissingExternalType;)V", 1, 1, new ClassBuilder.CodeConsumer() {
                            @Override
                            public void accept(CodeBuilder code) {
                                code.returnVoid();
                            }
                        });
        MemoryLoader loader = new MemoryLoader();
        loader.put("HasMissingParam", cb.build());

        Class<?> loaded = Class.forName("HasMissingParam", false, loader);
        System.out.println("LOADED:" + loaded.getName());

        try {
            loaded.getDeclaredMethods();
            System.out.println("METHODS:UNEXPECTED_OK");
        } catch (NoClassDefFoundError e) {
            System.out.println("METHODS:NoClassDefFoundError");
        }
    }
}
