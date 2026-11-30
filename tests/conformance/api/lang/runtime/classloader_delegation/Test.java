import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        byte[] bytes = ClassBuilder.of("CustomLoaded").withDefaultConstructor().build();
        MemoryLoader l1 = new MemoryLoader().put("CustomLoaded", bytes);
        MemoryLoader l2 = new MemoryLoader().put("CustomLoaded", bytes);
        Class<?> c1 = l1.loadClass("CustomLoaded");
        Class<?> c2 = l2.loadClass("CustomLoaded");
        if (c1 == c2 || c1.getClassLoader() != l1 || l1.loadClass("java.lang.String") != String.class) {
            throw new AssertionError("classloader delegation");
        }
        System.out.println("API.LANG.CLASSLOADER_DELEGATION passed");
    }
}
