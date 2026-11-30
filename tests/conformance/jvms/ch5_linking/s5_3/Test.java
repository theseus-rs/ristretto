import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        byte[] bytes = ClassBuilder.of("LoadedByCustom").withDefaultConstructor().build();
        MemoryLoader l1 = new MemoryLoader(Test.class.getClassLoader(), true);
        MemoryLoader l2 = new MemoryLoader(Test.class.getClassLoader(), true);
        Class<?> c1 = l1.define("LoadedByCustom", bytes);
        Class<?> c2 = l2.define("LoadedByCustom", bytes);
        if (c1 == c2 || c1.getClassLoader() != l1 || c2.getClassLoader() != l2) {
            throw new AssertionError("defining loader identity");
        }
        System.out.println("JVMS.5.3 passed");
    }
}
