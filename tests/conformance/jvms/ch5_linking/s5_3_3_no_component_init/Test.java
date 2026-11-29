public class Test {
    static boolean initialized;
    static class Component { static { initialized = true; } }
    public static void main(String[] args) throws Exception {
        Class<?> arr = Class.forName("[LTest$Component;", true, Test.class.getClassLoader());
        if (arr.getComponentType() != Component.class || initialized) {
            throw new AssertionError("array loading initialized component");
        }
        System.out.println("JVMS.5.3.3.NO_COMPONENT_INIT passed");
    }
}
