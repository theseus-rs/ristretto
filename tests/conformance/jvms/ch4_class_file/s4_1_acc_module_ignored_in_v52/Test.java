import support.ClassBuilder;
import support.MemoryLoader;

public class Test {
    public static void main(String[] args) throws Exception {
        // JVMS 4.1: In class file version 52.0 (Java 8), bit 0x8000 (ACC_MODULE in 53+) is ignored.
        byte[] v52WithAccModule = ClassBuilder.of("LegacyFlagged")
                .version(52, 0)
                .access(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_SUPER | ClassBuilder.ACC_MODULE)
                .withDefaultConstructor()
                .withMethodRawCode(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "id", "()I", 1, 0, new byte[] {
                    (byte) 0x10, 77,
                    (byte) 0xAC
                })
                .build();

        MemoryLoader loader = new MemoryLoader(Test.class.getClassLoader());
        Class<?> cls = loader.define("LegacyFlagged", v52WithAccModule);
        System.out.println("V52_OK:" + cls.getMethod("id").invoke(null));
    }
}
