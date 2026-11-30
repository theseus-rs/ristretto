import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        byte[] bytes = ClassBuilder.of("ArrayElem").withDefaultConstructor().build();
        final MemoryLoader definer = new MemoryLoader();
        Class<?> elem = definer.define("ArrayElem", bytes);
        ClassLoader delegator = new ClassLoader(definer) {
            @Override protected Class<?> loadClass(String name, boolean resolve) throws ClassNotFoundException {
                if ("ArrayElem".equals(name)) return elem;
                return super.loadClass(name, resolve);
            }
        };
        Class<?> arrA = Class.forName("[LArrayElem;", false, definer);
        Class<?> arrB = Class.forName("[LArrayElem;", false, delegator);
        if (arrA != arrB || arrA.getClassLoader() != definer || arrA.getComponentType() != elem) {
            throw new AssertionError("array loader identity");
        }
        System.out.println("JVMS.5.3.3 passed");
    }
}
