import support.*;
public class Test {
    static class ShadowParentLoader extends ClassLoader {
        @SuppressWarnings("unused")
        private final ClassLoader parent = null;
        ShadowParentLoader() { super(Test.class.getClassLoader()); }
        Class<?> define(String name, byte[] b) { return defineClass(name, b, 0, b.length); }
    }
    public static void main(String[] args) {
        ShadowParentLoader loader = new ShadowParentLoader();
        byte[] bytes = ClassBuilder.of("ShadowedTarget").withDefaultConstructor().build();
        Class<?> cls = loader.define("ShadowedTarget", bytes);
        if (cls.getClassLoader() != loader) throw new AssertionError("defining loader lost");
        System.out.println("JVMS.5.3.2 passed");
    }
}
