import support.ClassBuilder;
import support.MemoryLoader;

public class Test {
    public static void main(String[] args) throws Exception {
        // JVMS 4.2.1: binary class names may contain any character except '.', ';', '[', '/'.
        String internalName = "Pkg$1-a+b";
        ClassBuilder cb = ClassBuilder.of(internalName)
                .version(52, 0)
                .withDefaultConstructor()
                .withMethodRawCode(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "tag", "()I", 1, 0, new byte[] {
                    (byte) 0x10, 42, // bipush 42
                    (byte) 0xAC      // ireturn
                });
        byte[] bytes = cb.build();

        MemoryLoader loader = new MemoryLoader(Test.class.getClassLoader());
        Class<?> cls = loader.define(internalName, bytes);
        Object val = cls.getMethod("tag").invoke(null);
        System.out.println("NAME:" + cls.getName() + "|VAL:" + val);
    }
}
